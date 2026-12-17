#!/bin/sh
M=/src/target/debug/ri3-msg
foot -T one sh -c 'echo one; sleep 60' & sleep 1
foot -T two sh -c 'echo two; sleep 60' & sleep 1
$M split v; foot -T three sh -c 'echo three; sleep 60' & sleep 1
$M layout tabbed
$M focus left
$M -t get_binding_modes
$M mode resize; $M -t get_binding_state; $M mode default
$M '[title="one"] mark --add first'; $M -t get_marks
/src/target/debug/ri3-agent user-screenshot -o /src/target/e2e/commands.png >/dev/null
$M workspace 2 >/dev/null; foot -T four sh -c 'sleep 60' & sleep 1
$M -t get_workspaces | python3 -c "import json,sys; print([(w['name'], w['focused'], w['visible']) for w in json.load(sys.stdin)])"
$M workspace back_and_forth; $M bogus command; echo "bogus exit=$?"
$M -t get_version | head -c 120; echo
$M exit >/dev/null
