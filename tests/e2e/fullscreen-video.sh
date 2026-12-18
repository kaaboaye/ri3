#!/bin/sh
# A video in Chromium goes fullscreen like on YouTube, by a key and a click on the page, from a tab on a scaled monitor
# that does not start at 0,0. Runs under ri3-session as an agent session (see run-all.sh): it types, clicks and restarts.
M=/src/target/debug/ri3-msg
A="/src/target/debug/ri3-agent --session fullscreen-video"
E=/src/target/e2e
DIR=$(mktemp -d /dev/shm/ri3-fullscreen.XXXXXX)
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
tree() { $M -t get_tree | python3 /src/tests/e2e/places.py; }
# What the page sees, which it has in its title.
page() { tree | grep -oE '(page|fullscreen)[^*(]*'; }
page_is() { # description want: waits for it
    for _ in $(seq 100); do [ "$(page)" = "$2" ] && break; sleep 0.1; done
    check "$1" "$(page)" "$2"
}
restart() { $M restart >/dev/null; sleep 2; }

/src/tests/e2e/video-page.sh "$DIR"
$M 'workspace 3' >/dev/null
foot -T left sh -c 'exec sleep 120' & sleep 0.7
foot -T tab sh -c 'exec sleep 120' & sleep 0.7
$M 'split v; layout tabbed' >/dev/null
chromium --no-sandbox --test-type --no-first-run "--user-data-dir=$DIR/profile" "file://$DIR/page.html" >"$E/fullscreen-video-chromium.log" 2>&1 &
page_is "a video plays" "page playing"
check "in a tab" "$(tree)" "3: left T[tab page playing*]"
button=$($M -t get_tree | python3 -c "
import json, sys
def f(n): return n if n['focused'] else next(filter(None, map(f, n['nodes'] + n['floating_nodes'])), None)
n = f(json.load(sys.stdin)); r, w = n['rect'], n['window_rect']
print(r['x'] + w['x'] + 80, r['y'] + w['y'] + 87 + 150)")
# shellcheck disable=SC2086 # two numbers
$A left_click $button >/dev/null
page_is "a click on its button makes it fullscreen" "fullscreen 1280x720 playing"
sleep 1
check "it stays, on the whole monitor" "$(tree)" "3: left T[tab fullscreen 1280x720 playing*(1280x720+1280+0)]"
grim -o HEADLESS-2 "$E/fullscreen-video.png"
check "the video is in the picture" "$(python3 /src/tests/e2e/png.py "$E/fullscreen-video.png" | grep -c '^1920x1080 [01].[01].a.:9[0-9]%')" 1
$A key Escape >/dev/null
page_is "Escape ends it" "page playing"
check "and it is back in its tab" "$(tree)" "3: left T[tab page playing*]"
$A key f >/dev/null
page_is "a key on the page does it too" "fullscreen 1280x720 playing"
restart
page_is "it survives a restart of ri3" "fullscreen 1280x720 playing"
$A key super+f >/dev/null
page_is "the binding ends it, and the page knows" "page playing"
restart
# The page asked for fullscreen last, but the user ended it since.
check "another restart does not bring it back" "$(tree)" "3: left T[tab page playing*]"
# The binding gives the window the whole monitor without telling it that it is fullscreen: Chromium keeps its tabs and
# toolbar, as it did on X11 under i3.
$A key super+f >/dev/null
sleep 0.5
check "the binding gives it the whole monitor" "$(tree)" "3: left T[tab page playing*(1280x720+1280+0)]"
page_is "with its tabs" "page playing"
grim -o HEADLESS-2 "$E/fullscreen-video-binding.png"
$A key Escape >/dev/null
sleep 0.5
check "Escape is the page's then" "$(tree)" "3: left T[tab page playing*(1280x720+1280+0)]"
$A key f >/dev/null
page_is "in a window that is fullscreen already" "fullscreen 1280x720 playing"
$A key Escape >/dev/null
page_is "Escape gets back to the binding's" "page playing"
check "on the whole monitor" "$(tree)" "3: left T[tab page playing*(1280x720+1280+0)]"
$A key f >/dev/null
page_is "the page again" "fullscreen 1280x720 playing"
restart
page_is "over a restart" "fullscreen 1280x720 playing"
$A key f >/dev/null
page_is "and back" "page playing"
check "to the binding's" "$(tree)" "3: left T[tab page playing*(1280x720+1280+0)]"
$A key super+f >/dev/null
sleep 0.5
check "which the binding ends" "$(tree)" "3: left T[tab page playing*]"
$A key F11 >/dev/null
page_is "F11 is Chromium's own fullscreen" "page without tabs playing"
check "on the whole monitor too" "$(tree)" "3: left T[tab page without tabs playing*(1280x720+1280+0)]"
$A key F11 >/dev/null
page_is "until F11 again" "page playing"
check "back in its tab" "$(tree)" "3: left T[tab page playing*]"

$M '[class="chromium"] kill' >/dev/null
sleep 0.5
echo "== $fails failures"
rm -rf "$DIR"
$M exit >/dev/null
