#!/bin/sh
# Clicks land where they should in a browser. Chromium keeps a margin for its shadow around its window, also in a tile,
# which ri3 neither shows nor may count. Runs as an agent session (see run-all.sh), so it can click.
M=/src/target/debug/ri3-msg
A="/src/target/debug/ri3-agent --session browser"
DIR=$(mktemp -d /dev/shm/ri3-browser.XXXXXX)
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
cat >"$DIR/page.html" <<'HTML'
<title>loading</title><body style="margin:0">
<script>
let clicks = 0
onclick = e => document.title = `click ${++clicks}: ${e.clientX} from the left, ${innerHeight - e.clientY} from the bottom`
// Chromium drops clicks that come before the page was drawn.
onload = () => requestAnimationFrame(() => setTimeout(() => document.title = 'ready', 300))
</script>
HTML
# The browser's title, and the left and bottom edge of its place.
browser() { $M -t get_tree | python3 -c "
import json, sys
def f(n): return n if n.get('app_id') == 'chromium' or (n.get('window_properties') or {}).get('class') == 'chromium' else next(filter(None, map(f, n['nodes'] + n['floating_nodes'])), None)
n = f(json.load(sys.stdin))
if n:
    r, w = n['rect'], n['window_rect']
    print(r['x'] + w['x'], r['y'] + w['y'] + w['height'], n['name'].removesuffix(' - Chromium'))"; }
title_is() { # description want: waits for it
    for _ in $(seq 100); do case "$(browser)" in *"$2"*) break ;; esac; sleep 0.1; done
    check "$1" "$(browser | cut -d' ' -f3-)" "$2"
}
n=0
click() { # description
    n=$((n + 1))
    # shellcheck disable=SC2046 # two numbers and a title
    set -- "$1" $(browser)
    $A left_click $(($2 + 100)) $(($3 - 200)) >/dev/null
    title_is "$1" "click $n: 100 from the left, 200 from the bottom"
}

foot -T left sh -c 'exec sleep 120' & sleep 0.7
chromium --no-sandbox --test-type --no-first-run "--user-data-dir=$DIR/profile" "file://$DIR/page.html" >/src/target/e2e/browser-chromium.log 2>&1 &
title_is "a page opens" ready
click "in a tile"
$M '[class="chromium"] focus; split v; layout tabbed' >/dev/null; sleep 0.5
click "in a tab"
$M '[class="chromium"] floating enable, resize set 700 500, move position 300 100' >/dev/null; sleep 0.7
click "in a floating window"
$M '[class="chromium"] floating disable, fullscreen enable' >/dev/null; sleep 0.7
click "in fullscreen"
$M '[class="chromium"] kill' >/dev/null
sleep 0.5
echo "== $fails failures"
rm -rf "$DIR"
$M exit >/dev/null
