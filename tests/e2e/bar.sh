#!/bin/sh
# The bar and the layer shell. ri3 starts ri3-bar for tests/e2e/bar.config's bar block (top, i3status): it
# reserves its space, shows workspaces, the binding mode and i3status, follows `bar` commands and reloads.
# An agent session with tests/e2e/bar-agent.config (bottom bar, scripted status command) is driven with
# ri3-agent for clicks on the bar and a launcher's keyboard focus (crates/ri3-bar/examples/layer_probe.rs).
#
#   ./dev cargo build --workspace --examples
#   ./dev sh -c 'target/debug/ri3 --backend headless --headless-outputs 1280x720 \
#       -c /src/tests/e2e/bar.config --exec /src/tests/e2e/bar.sh'
M=/src/target/debug/ri3-msg
A=/src/target/debug/ri3-agent
E=/src/target/e2e
PROBE=/src/target/debug/examples/layer_probe
fails=0
# This ri3's bar processes: other scenarios run side by side.
RI3=$PPID
bars() { pgrep "$@" -x -P $RI3 i3bar; }
check() {
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
# Rects of the visible workspace and its windows: "ws x,y wxh" and "win x,y wxh" lines.
rects() {
    python3 -c '
import json, sys
tree = json.load(sys.stdin)
def visit(n, visible):
    if n["type"] == "workspace":
        visible = n["name"] == sys.argv[1]
        if visible: print("ws %(x)d,%(y)d %(width)dx%(height)d" % n["rect"])
    elif visible and not n["nodes"] and n["type"] == "con":
        print("win %(x)d,%(y)d %(width)dx%(height)d" % n["rect"])
    for c in n["nodes"] + n["floating_nodes"]: visit(c, visible)
visit(tree, False)' "$1"
}
focused_ws() { python3 -c 'import json,sys; print([w["name"] for w in json.load(sys.stdin) if w["focused"]][0])'; }
ws_rect() { $M -t get_tree | rects "$1" | grep '^ws' | cut -d' ' -f2-; }

sleep 2
foot -T one sh -c 'sleep 120' & sleep 1
foot -T two sh -c 'sleep 120' & sleep 1
$M workspace 3 >/dev/null; foot -T three sh -c 'sleep 120' & sleep 1
$M workspace 1 >/dev/null; sleep 1

echo "== bar process and status command"
$M -t get_bar_config; echo
$M -t get_bar_config bar-0; echo
check "bar processes" "$(bars -c)" 1
# Each bar is the leader of a process group with its status command; other scenarios run their bars side by side.
check "i3status processes" "$(pgrep -c -x -g "$(bars)" i3status)" 1

echo "== the bar reserves its space"
$M -t get_tree | rects 1
check "workspace below the top bar" "$(ws_rect 1)" "0,23 1280x697"
check "only the three windows in the tree" "$($M -t get_tree | python3 -c '
import json, sys
def leaves(n): return sum(leaves(c) for c in n["nodes"] + n["floating_nodes"]) if n["nodes"] or n["floating_nodes"] else int(n["type"] == "con")
print(leaves(json.load(sys.stdin)))')" 3
check "windows below the bar" "$($M -t get_tree | rects 1 | awk '$1 == "win" { split($2, p, ","); if (p[2] < 23) bad++ } END { print bad + 0 }')" 0

echo "== binding mode indicator, screenshot"
$M mode resize >/dev/null; sleep 1
$A user-screenshot -o $E/bar.png
$M mode default >/dev/null

echo "== bar commands"
$M bar mode invisible >/dev/null; sleep 1
check "invisible bar frees its space" "$(ws_rect 1)" "0,0 1280x720"
$M bar mode hide >/dev/null; $M bar hidden_state show >/dev/null; sleep 1
check "hide mode bar shown over windows" "$(ws_rect 1)" "0,0 1280x720"
$A user-screenshot -o $E/bar-hide-shown.png >/dev/null
$M bar mode dock >/dev/null; sleep 1
check "docked again" "$(ws_rect 1)" "0,23 1280x697"

echo "== reload replaces the bar"
old=$(bars)
$M reload >/dev/null; sleep 2
check "one bar after reload" "$(bars -c)" 1
check "one i3status after reload" "$(pgrep -c -x -g "$(bars | paste -sd,)" i3status)" 1
check "the old one ended" "$(pgrep -c -x -g "$old" i3status)" 0
check "new bar process" "$([ "$(bars)" != "$old" ] && echo yes)" yes
check "space still reserved" "$(ws_rect 1)" "0,23 1280x697"

echo "== agent session: clicks and launcher focus"
S=bartest
SOCK=$XDG_RUNTIME_DIR/ri3/agent-$S.sock
N="env I3SOCK=$SOCK RI3SOCK=$SOCK $M"
rm -f $E/bar-clicks.log $E/bar-typed.txt $E/probe-*.log
$M workspace 5 >/dev/null
/src/target/debug/ri3 --agent $S -c /src/tests/e2e/bar-agent.config --ipc-socket "$SOCK" >$E/bar-agent.log 2>&1 &
sleep 3
# Hand the keyboard back to the user's window so the agent may act.
$M workspace 1 >/dev/null; sleep 1
$A --session $S launch "foot -T inner sh -c 'cat > $E/bar-typed.txt'" >/dev/null; sleep 2
$N workspace 2 >/dev/null
$A --session $S launch "foot -T inner2 sh -c 'sleep 120'" >/dev/null; sleep 2
size=$($N -t get_outputs | python3 -c 'import json,sys; r=[o for o in json.load(sys.stdin) if o["active"]][0]["rect"]; print(r["width"], r["height"])')
W=${size% *}; H=${size#* }
Y=$((H - 11))
$N -t get_tree | rects 2
check "agent workspace above the bottom bar" "$($N -t get_tree | rects 2 | grep '^ws' | cut -d' ' -f2-)" "0,0 ${W}x$((H - 23))"
$A --session $S left_click 9 $Y >/dev/null; sleep 1
check "click on button 1" "$($N -t get_workspaces | focused_ws)" 1
$A --session $S scroll 30 $Y down 1 >/dev/null; sleep 1
check "scroll down to the next workspace" "$($N -t get_workspaces | focused_ws)" 2
$A --session $S scroll 30 $Y up 1 >/dev/null; sleep 1
check "scroll up to the previous one" "$($N -t get_workspaces | focused_ws)" 1
$A --session $S right_click 9 $Y >/dev/null; sleep 1
check "bindsym button3 in the bar block" "$($N -t get_binding_state)" '{"name":"resize"}'
$N mode default >/dev/null; sleep 1
$A --session $S left_click $((W - 3)) $Y >/dev/null; sleep 1
check "click event to the status command" \
    "$(python3 -c 'import json,sys; e=json.loads(open(sys.argv[1]).read().split("\n")[1]); print(e["name"], e["instance"], e["button"], e["relative_y"], e["height"])' $E/bar-clicks.log)" \
    "clickme right 1 12 23"
$A --session $S screenshot -o $E/bar-agent.png

$A --session $S launch "$PROBE exclusive > $E/probe-exclusive.log" >/dev/null; sleep 2
$A --session $S type hi >/dev/null
$A --session $S left_click 50 50 >/dev/null
$A --session $S type ! >/dev/null
$A --session $S key Escape >/dev/null; sleep 1
check "exclusive launcher has the keyboard" "$(tr '\n' ' ' < $E/probe-exclusive.log)" "focus key h key i key ! escape "
$A --session $S type back >/dev/null; $A --session $S key Return >/dev/null; sleep 1

$A --session $S launch "$PROBE on_demand > $E/probe-on-demand.log" >/dev/null; sleep 2
$A --session $S type a >/dev/null
$A --session $S left_click 50 50 >/dev/null; sleep 1
$A --session $S type b >/dev/null
$A --session $S left_click $((W / 2)) $(((H - 23) / 2)) >/dev/null; sleep 1
$A --session $S type c >/dev/null
$A --session $S key Escape >/dev/null; sleep 1
$A --session $S type d >/dev/null; $A --session $S key Return >/dev/null; sleep 1
check "on-demand launcher: focus on map, click away, click back" \
    "$(tr '\n' ' ' < $E/probe-on-demand.log)" "focus key a unfocus focus key c escape "
check "keyboard returns to the window" "$(tr '\n' ' ' < $E/bar-typed.txt)" "back bd "

$N bar mode hide >/dev/null; sleep 1
check "hide mode bar frees its space" "$($N -t get_tree | rects 1 | grep '^ws' | cut -d' ' -f2-)" "0,0 ${W}x$H"
$N -t subscribe -m '["bar_state_update"]' >$E/bar-state.log &
sub=$!
sleep 1
$A --session $S hold_key super 2 >/dev/null &
sleep 1
$A --session $S screenshot -o $E/bar-agent-modifier.png >/dev/null
sleep 2
kill $sub
check "modifier shows the hide mode bar" "$(grep visible_by_modifier $E/bar-state.log | tr '\n' ' ')" \
    '{"id":"bar-0","visible_by_modifier":true} {"id":"bar-0","visible_by_modifier":false} '

$N exit >/dev/null 2>&1; sleep 1
echo "== $fails failures"
$M exit >/dev/null
