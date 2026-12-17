#!/bin/sh
# `globalShortcut` of an Electron app (tests/e2e/electron-shortcut), which goes through the GlobalShortcuts portal on
# Wayland. Run it like app-shortcuts.sh (see there), without its config. Needs electron.
set -u
M=$BIN/ri3-msg
work=$(mktemp -d /tmp/ri3-shortcuts-electron.XXXXXX) || exit 1
failures=0
eventually() { # description want command…: checks that the command prints that before long
    what=$1 want=$2
    shift 2
    for _ in $(seq 60); do [ "$("$@" 2>/dev/null)" = "$want" ] && break; sleep 0.2; done
    got=$("$@")
    if [ "$got" = "$want" ]; then echo "ok   $what: $got"; else echo "FAIL $what: got '$got', want '$want'"; failures=$((failures + 1)); fi
}
question() { $M -t shortcuts | jq -r '.question // empty | .shortcuts[0].trigger'; }
presses() { $M -t get_tree | jq -r '.. | .name? // empty' | grep -c '^press '; }
running() { $M -t shortcuts | jq -r '[.apps[].running] | any'; }
press() { $M -q '[title="^typed$"] focus'; sleep 0.2; wtype -M ctrl -M shift -k 8 -m shift -m ctrl; }
start() {
    electron --no-sandbox --user-data-dir="$work/profile" /src/tests/e2e/electron-shortcut >>/src/target/e2e/app-shortcuts-electron.log 2>&1 &
    electron=$!
}
printf '[Desktop Entry]\nType=Application\nName=Electron test\nExec=true\n' >"$APPS/org.ri3.Electron.desktop"
"$BIN/examples/test_client" keys typed >/dev/null &

start
eventually "the app asks for its shortcut" CTRL+SHIFT+8 question
$M -t shortcuts '{"action":"allow"}' >/dev/null
eventually "and has it" true running
press
eventually "it works in another window" 1 presses
$M -q restart
sleep 2
eventually "ri3 restarts" true running
press
eventually "it still works" 2 presses
kill $electron
eventually "the app ends" false running
start
eventually "started again it has it" true running
sleep 1
eventually "without a question" "" question
press
eventually "and it works" 1 presses

rm -rf "${work:?}"
if [ "$failures" -eq 0 ]; then echo "app-shortcuts-electron: all checks passed"; else echo "app-shortcuts-electron: $failures check(s) failed"; fi
