#!/bin/sh
# Runs inside ri3's session: start a terminal, take a screenshot, exit.
foot sh -c 'echo hello from ri3; sleep 30' &
gtk3-demo >/dev/null 2>&1 &
sleep 3
/src/target/debug/ri3-agent user-screenshot -o /src/target/e2e/smoke.png
/src/target/debug/ri3-msg nop smoke test
/src/target/debug/ri3-msg -t get_version
/src/target/debug/ri3-msg 'focus left'; echo "exit status $?"
/src/target/debug/ri3-msg exit
