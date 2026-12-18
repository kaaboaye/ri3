#!/bin/sh
# Windows that ask to be moved or resized with the pointer while a button is held in them: a GTK header bar on Wayland
# (`xdg_toplevel.move`) and on X11 (`_NET_WM_MOVERESIZE`), and an X11 window that asks to be resized. As in i3 only
# floating windows can; tiled ones stay. Runs as an agent session (see run-all.sh), so it can use the mouse.
A="/src/target/debug/ri3-agent --session moveresize"
M=/src/target/debug/ri3-msg
W="python3 /src/tests/e2e/x11_window.py"
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
rect() { # title: x y width height of its container
    $M -t get_tree | python3 -c '
import json, sys
def walk(n):
    if n.get("name") == sys.argv[1] and n["type"] == "con" and not n["nodes"]:
        r = n["rect"]
        print(r["x"], r["y"], r["width"], r["height"])
        return True
    return any(walk(c) for c in n["nodes"] + n["floating_nodes"])
walk(json.load(sys.stdin))' "$1"
}
wait_for() { for _ in $(seq 50); do [ -n "$(rect "$1")" ] && return; sleep 0.1; done; }
drag() { # x y dx dy: press, move in steps, release; slowly, as a busy app may take its time to start a move
    $A left_mouse_down "$1" "$2" >/dev/null
    sleep 0.4
    $A mouse_move $(($1 + $3 / 2)) $(($2 + $4 / 2)) >/dev/null
    sleep 0.4
    $A mouse_move $(($1 + $3)) $(($2 + $4)) >/dev/null
    sleep 0.4
    $A left_mouse_up >/dev/null
    sleep 0.6
}
moved() { # before after: how far the container moved, and whether its size stayed
    set -- $1 $2
    echo "$(($5 - $1)),$(($6 - $2)) $([ "$3x$4" = "$7x$8" ] && echo same-size || echo "$3x$4 to $7x$8")"
}

for backend in wayland x11; do
    title="headerbar-$backend"
    GDK_BACKEND=$backend python3 /src/tests/e2e/headerbar_gtk.py "$title" &
    wait_for "$title"
    $M "[title=\"^$title\$\"] floating enable, move position 200 150" >/dev/null
    sleep 1
    before=$(rect "$title")
    set -- $before
    # The middle of the header bar, a little below the window's top edge (titlebar and shadow come first).
    drag $(($1 + $3 / 2)) $(($2 + 50)) 150 80
    check "a floating $backend window follows its header bar" "$(moved "$before" "$(rect "$title")")" "150,80 same-size"
    $M "[title=\"^$title\$\"] floating disable" >/dev/null
    sleep 0.6
    before=$(rect "$title")
    set -- $before
    drag $(($1 + $3 / 2)) $(($2 + 50)) 150 80
    check "a tiled $backend window stays" "$(moved "$before" "$(rect "$title")")" "0,0 same-size"
    $M "[title=\"^$title\$\"] kill" >/dev/null
    sleep 0.3
done

# An X11 window that asks to be resized at its bottom right corner while the button is down in it.
$W resize-me --geometry 300x200+0+0 >/dev/null &
helper=$!
wait_for resize-me
$M '[title="^resize-me$"] floating enable, move position 300 200' >/dev/null
sleep 0.4
before=$(rect resize-me)
set -- $before
x=$(($1 + $3 - 20)) y=$(($2 + $4 - 20))
id=$(xdotool search --name '^resize-me$' | head -1)
$A left_mouse_down $x $y >/dev/null
sleep 0.2
$W --send _NET_WM_MOVERESIZE "$id" $x $y 4 1 1
sleep 0.2
$A mouse_move $((x + 60)) $((y + 40)) >/dev/null
$A left_mouse_up >/dev/null
sleep 0.4
set -- $before $(rect resize-me)
check "an X11 window resizes itself by its corner" "$(($7 - $3))x$(($8 - $4)) at $(($5 - $1)),$(($6 - $2))" "60x40 at 0,0"
kill $helper
[ $fails = 0 ] && echo "all checks passed"
$M exit >/dev/null
