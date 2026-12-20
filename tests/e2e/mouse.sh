#!/bin/sh
# The mouse like in i3, driven through injected pointer events: focus_follows_mouse, clicks and scrolling on
# tabs, mouse bindings on the clicked window (titlebar and --whole-window), resizing by dragging a border,
# floating_modifier drags, tiling drags by the titlebar and with the swap modifier. Runs as an agent session
# (`--agent mouse`) whose socket accepts pointer actions.
A="/src/target/debug/ri3-agent --session mouse"
M=/src/target/debug/ri3-msg
L="python3 /src/tests/e2e/layout.py"
step() { sleep 0.4; echo "$1: $($M -t get_tree | $L $2)"; }
for t in A B C; do foot -T $t sh -c 'sleep 60' & sleep 0.7; done
step "three windows"
$A mouse_move 213 360 >/dev/null; step "pointer onto A"
$A mouse_move 640 360 >/dev/null; step "pointer onto B"
# The layout changes under the resting pointer: moving on where B was (and where ri3 remembers B), it is in A now.
$A mouse_move 645 360 >/dev/null
$M 'move left' >/dev/null; $A mouse_move 650 360 >/dev/null; step "B moved left, the pointer moves on in A"
$M '[title="B"] move right' >/dev/null

$M '[title="C"] focus; layout tabbed' >/dev/null
$A mouse_move 100 8 >/dev/null; step "tabbed, pointer over tab A (no switch)"
$A left_click 100 8 >/dev/null; step "click on tab A"
$A scroll 640 8 down 1 >/dev/null; step "scroll down on the tabs"
$A scroll 640 8 up 1 >/dev/null; step "scroll up on the tabs"
$A middle_click 1066 8 >/dev/null; step "middle click on tab C (bindsym button2 kill)"

$M 'layout splith' >/dev/null; sleep 0.3
$A left_click_drag 640 360 840 360 >/dev/null; step "drag the border between A and B 200 px right" --rects
$A right_click 1000 360 --mod ctrl >/dev/null; step "ctrl+right click in B (--whole-window binding)"
# foot only takes whole character cells, and the container follows it: 400x297 is one of those sizes.
$M '[title="B"] resize set 400 297, move position 700 200' >/dev/null; sleep 0.3
$A left_mouse_down 900 300 --mod super >/dev/null; $A mouse_move 950 350 >/dev/null; $A mouse_move 1000 400 >/dev/null
$A left_mouse_up >/dev/null; step "super+drag floating B by 100,100" --rects
$A left_mouse_down 1198 595 >/dev/null; $A mouse_move 1220 620 >/dev/null; $A mouse_move 1248 645 >/dev/null
$A left_mouse_up >/dev/null; sleep 0.6 # foot waits a moment before it draws a new size
step "drag the bottom right corner of B's border by 50,50" --rects

$M '[title="B"] floating disable' >/dev/null
foot -T C sh -c 'sleep 60' & sleep 0.8
$M '[title="A"] resize set width 33 ppt' >/dev/null
step "tiled again"
$A left_click_drag 100 8 1270 360 >/dev/null; step "drag A's titlebar to the right screen edge"
$A left_mouse_down 1100 400 --mod super+shift >/dev/null; $A mouse_move 700 380 >/dev/null; $A mouse_move 480 360 >/dev/null
$A left_mouse_up >/dev/null; step "super+shift drag A onto C (swap)"

# While ri3 drags a window, the window does not see the pointer (i3 grabs it): no enter and leave at each step of the
# drag, as each layout of the drag had given it back to the window under it.
crossings=$(mktemp /dev/shm/ri3-mouse.XXXXXX)
/src/target/debug/examples/test_client pointer P >"$crossings" & sleep 0.7
$M '[title="P"] floating enable, resize set 300 200, move position 100 100' >/dev/null; sleep 0.3
$A mouse_move 200 200 >/dev/null; sleep 0.2
before=$(wc -l <"$crossings")
$A left_mouse_down 200 200 --mod super >/dev/null
for x in 220 240 260 280 300; do $A mouse_move $x 220 >/dev/null; sleep 0.05; done
$A left_mouse_up >/dev/null; sleep 0.3
echo "super+drag a window that says where the pointer is: $(tail -n +$((before + 1)) "$crossings" | grep -xE 'enter|leave' | paste -sd' ')"
rm -f "$crossings"
$M exit >/dev/null
