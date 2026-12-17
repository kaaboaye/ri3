#!/bin/sh
# Pictures and colors of the screen for apps, through xdg-desktop-portal (Screenshot): monitors with different scales,
# windows, areas, who has to agree, the lock screen. Run it with
#
#     ./dev tests/e2e/with-portal.sh debug 1920x1080,1280x720 /src/tests/e2e/screenshot.sh screenshot.config
#
# The app is crates/ri3/examples/screenshot_client.rs. What it gets is compared with what grim takes, pixel by pixel. The
# frontend's dialog, the mouse and a sandboxed app are in tests/vm.
set -u
M=$BIN/ri3-msg
E=/src/target/e2e
P="python3 /src/tests/e2e/pictures.py"
work=$(mktemp -d /tmp/ri3-screenshot.XXXXXX) || exit 1
failures=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; failures=$((failures + 1)); fi
}
wait_for() { # condition
    for _ in $(seq 50); do eval "$1" >/dev/null 2>&1 && return; sleep 0.1; done
    echo "FAIL waited in vain for: $1"
    failures=$((failures + 1))
}
con_of() { $M -t get_tree | jq -r --arg t "$1" '.. | objects | select(.window_properties?.title == $t) | .id' | head -n1; }
open_window() { # title color
    foot -T "$1" -o "colors-dark.background=$2" sh -c "printf '\033[?25l$1'; exec sleep 100" 2>/dev/null &
    wait_for "[ -n \"\$(con_of $1)\" ]"
}
question() { $M -t screenshot | jq -r '.question.wanted // "none"'; }
permit() { # yes|no|ask: what the frontend remembers about the app
    gdbus call --session --dest org.freedesktop.impl.portal.PermissionStore --object-path /org/freedesktop/impl/portal/PermissionStore \
        --method org.freedesktop.impl.portal.PermissionStore.SetPermission screenshot true screenshot org.ri3.Shot "['$1']" >/dev/null
}
app() { # args…: asks and waits for the answer; the picture is in $work/shot.png
    rm -f "${work:?}/shot.png"
    "$BIN/examples/screenshot_client" --app org.ri3.Shot --copy "$work/shot.png" "$@" >"$work/answer" 2>&1
}
asks() { # answer-json args…: asks, answers ri3's question, waits for the app
    answer=$1
    shift
    app "$@" &
    asking=$!
    wait_for '[ "$(question)" != none ]'
    asked=$(question)
    $M -t screenshot "$answer" | jq -r 'select(.success | not) | .error'
    wait $asking
}
answer() { cut -d' ' -f1-2 "$work/answer" | sed 's/ file.*//'; }

printf '[Desktop Entry]\nType=Application\nName=Shooter\nExec=true\n' >"$APPS/org.ri3.Shot.desktop"
open_window red cc2222
open_window green 22aa22
$M -q 'focus output HEADLESS-2'
open_window blue 2222cc
open_window hidden aa22aa
$M -q '[title="^hidden$"] move container to workspace 7'
$M -q '[title="^red$"] focus'
sleep 0.5
grim -o HEADLESS-1 "$work/one.png"
grim -o HEADLESS-2 "$work/two.png"
check "the version GTK wants" "$("$BIN/examples/screenshot_client" version)" "version 2"

# ----- the whole screen, agreed to before -----
permit yes
app shot
check "the whole screen without a question" "$(answer)" "uri"
check "both monitors at the scale of the sharper one" "$($P "$work/shot.png")" 3840x1080
check "the sharp one pixel by pixel" "$($P "$work/one.png" "$work/shot.png" 0 0)" same
check "the other one enlarged, in its color" "$($P "$work/shot.png" 2900 500)" 2222cc
file=$(sed 's|^uri file://||; s/%20/ /g; s/%28/(/; s/%29/)/' "$work/answer")
check "the file is the user's alone" "$(stat -c %a "$file")" 600
permit no
app shot
check "an app the user does not trust gets nothing" "$(answer)" "refused 2"

# ----- chosen on the screen -----
asks '{"action":"pick","output":"HEADLESS-1"}' shot --interactive
check "but may let the user choose" "$asked $(answer)" "picture uri"
check "one monitor has its own pixels, and the question is not in the picture" "$($P "$work/shot.png" "$work/one.png" 0 0)" same
app shot --interactive &
wait_for '[ "$(question)" != none ]'
sleep 0.2
"$BIN/ri3-agent" user-screenshot -o "$E/screenshot-picker.png" >/dev/null
check "offers" "$($M -t screenshot | jq -r '[.question.picker.candidates[].kind] | unique | join(" ")')" "output screen window workspace"
check "marks the monitor with the focus" "$($M -t screenshot | jq -r '.question.picker | .candidates[.selected].output')" HEADLESS-1
wtype -k Escape
wait $!
check "Escape is no" "$(answer)" "refused 1"
asks '{"action":"pick","output":"*"}' shot --interactive
check "all monitors" "$($P "$work/shot.png")" 3840x1080
asks "{\"action\":\"pick\",\"con_id\":$(con_of hidden)}" shot --interactive
check "a window on a hidden workspace" "$(answer) $($P "$work/shot.png" 50 100)" "uri aa22aa"
asks "{\"action\":\"pick\",\"con_id\":$(con_of red)}" shot --interactive
check "a window" "$($P "$work/shot.png") $($P "$work/shot.png" 500 500)" "954x1074 cc2222"
check "without its border, pixel by pixel" "$($P "$work/shot.png" "$work/one.png" 3 3)" same
asks '{"action":"pick","area":[100.6667,50,200,100]}' shot --interactive
check "an area" "$(answer) $($P "$work/shot.png")" "uri 300x150"
check "down to the pixel" "$($P "$work/shot.png" "$work/one.png" 151 75)" same
asks '{"action":"pick","area":[1180,100,200,100]}' shot --interactive
check "an area across both" "$($P "$work/shot.png") $($P "$work/shot.png" 50 75) $($P "$work/shot.png" 250 75)" "300x150 22aa22 2222cc"
asks '{"action":"cancel"}' shot --interactive
check "refused" "$(answer)" "refused 1"

# ----- colors -----
asks '{"action":"pick","point":[300,300]}' color
check "a color" "$asked $(answer)" "color color cc2222"
app color &
wait_for '[ "$(question)" = color ]'
$M -q '[title="^blue$"] focus' # warps the pointer to the other monitor
sleep 0.3
"$BIN/ri3-agent" user-screenshot -o "$E/screenshot-color.png" >/dev/null
shown() { $M -t screenshot | jq -r .question.color; }
check "the magnifying glass shows the color at the pointer" "$(shown)" 2222cc
$M -q 'workspace 7'
sleep 0.3
check "also when the screen changes below it" "$(shown)" aa22aa
$M -q 'workspace 2'
sleep 0.3
wtype -k Right -k Return
wait $!
check "Enter takes the color at the pointer" "$(answer)" "color 2222cc"

# ----- an app that gives up, the lock screen -----
"$BIN/examples/screenshot_client" --app org.ri3.Shot shot --interactive >/dev/null &
wait_for '[ "$(question)" != none ]'
kill $!
wait_for '[ "$(question)" = none ]'
check "the question goes with the app" "$(question)" none
permit yes
app shot --interactive &
asking=$!
wait_for '[ "$(question)" != none ]'
"$BIN/examples/test_client" lock "$work/unlock" >"$work/locker" &
wait $asking
check "locking answers no" "$(question) $(answer)" "none refused 1"
sleep 0.3
app shot
check "nothing is taken behind the lock screen" "$(answer)" "refused 2"
app color
check "no color either" "$(answer)" "refused 2"
touch "$work/unlock"
sleep 0.5
app shot
check "unlocked, it works again" "$(answer)" "uri"
for _ in 1 2 3 4 5 6 7 8 9 10 11; do app shot; done
check "old pictures are deleted" "$(ls "$XDG_RUNTIME_DIR/ri3/screenshots" | wc -l)" 10
$M -q exit
wait_for '[ ! -e "$XDG_RUNTIME_DIR/ri3/screenshots" ]'
check "all of them when ri3 exits" "$(ls -d "$XDG_RUNTIME_DIR/ri3/screenshots" 2>/dev/null)" ""

rm -rf "${work:?}"
if [ "$failures" -eq 0 ]; then echo "screenshot: all checks passed"; else echo "screenshot: $failures check(s) failed"; fi
