#!/bin/sh
foot sh -c 'echo one; sleep 60' &
sleep 1
foot sh -c 'echo two; sleep 60' &
sleep 1
foot sh -c 'echo three; sleep 60' &
sleep 2
/src/target/debug/ri3-agent user-screenshot -o /src/target/e2e/layout.png
/src/target/debug/ri3-msg -t get_workspaces
/src/target/debug/ri3-msg -t get_tree > /src/target/e2e/tree.json
/src/target/debug/ri3-msg exit >/dev/null
