#!/bin/sh
# Global shortcuts of a real app: a Chromium extension's command (tests/e2e/global-command-extension), over a restart of
# ri3 and of Chromium, allowed and refused. Run it like app-shortcuts.sh (see there), without its config.
set -u
M=$BIN/ri3-msg
E=/src/target/e2e
work=$(mktemp -d /tmp/ri3-shortcuts-chromium.XXXXXX) || exit 1
failures=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; failures=$((failures + 1)); fi
}
eventually() { # description want command…: checks that the command prints that before long
    what=$1 want=$2
    shift 2
    for _ in $(seq 60); do [ "$("$@" 2>/dev/null)" = "$want" ] && break; sleep 0.2; done
    check "$what" "$("$@")" "$want"
}
question() { $M -t shortcuts | jq -r '.question // empty | .shortcuts[0] | "\(.description): \(.trigger)"' ; }
opened() { $M -t get_tree | jq -r '.. | .name? // empty' | grep -c '^command go'; } # windows the command opened
running() { $M -t shortcuts | jq -r '[.apps[].running] | any'; }
press() { $M -q '[title="^typed$"] focus'; sleep 0.2; wtype -M ctrl -M shift -k 7 -m shift -m ctrl; }
chromium() { # profile
    /usr/bin/chromium --no-sandbox --user-data-dir="$work/$1" --no-first-run --ozone-platform=wayland \
        --load-extension=/src/tests/e2e/global-command-extension \
        --disable-features=DisableLoadExtensionCommandLineSwitch about:blank >>"$E/shortcuts-chromium.log" 2>&1 &
    chromium=$!
}
# Chromium calls itself this, but the file Arch installs has another name: without it the portal refuses the app.
printf '[Desktop Entry]\nType=Application\nName=Chromium\nExec=chromium\nNoDisplay=true\n' \
    >"$APPS/org.chromium.Chromium.desktop"
"$BIN/examples/test_client" keys typed >"$work/keys" &

chromium one
eventually "Chromium asks for its shortcut" "Go from anywhere: CTRL+SHIFT+7" question
$M -t shortcuts '{"action":"allow"}' >/dev/null
eventually "and has it" true running
press
eventually "the shortcut works in another window" 1 opened
check "which sees only the modifiers" "$(grep -c 'key 7\|key ampersand' "$work/keys")" 0
$M -q restart
sleep 2
eventually "ri3 restarts" true running
press
eventually "Chromium does not have to register again" 2 opened
kill $chromium
eventually "Chromium ends" false running
# Its portal session may end before it does: started again while it still closes, Chromium gives its page to it,
# or gives up (`SingletonLock: File exists`).
wait $chromium
chromium one
eventually "started again it has it without a question" true running
sleep 1
check "indeed" "$(question)" ""
press
eventually "and it works" 1 opened
kill $chromium
eventually "Chromium ends" false running

$M -t shortcuts '{"action":"forget","app_id":"org.chromium.Chromium"}' >/dev/null
chromium two
eventually "after revoking it asks" "Go from anywhere: CTRL+SHIFT+7" question
$M -t shortcuts '{"action":"cancel"}' >/dev/null
sleep 1
press
sleep 0.5
check "refused, nothing happens" "$(opened)" 0
check "and it does not ask again" "$(question)" ""

rm -rf "${work:?}"
if [ "$failures" -eq 0 ]; then echo "app-shortcuts-chromium: all checks passed"; else echo "app-shortcuts-chromium: $failures check(s) failed"; fi
