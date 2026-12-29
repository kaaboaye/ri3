#!/bin/sh
# Clicks land where they should in a browser. Chromium keeps a margin for its shadow around its window, also in a tile,
# which ri3 neither shows nor may count. And a new window gets its keys without a click. Runs as an agent session (see run-all.sh), so it can click.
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
onkeydown = e => document.title = `key ${e.key}`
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

# A window hears of the focus only with its first picture, and then gets what was typed since, in order.
T=/src/target/debug/examples/test_client
heard() { tr '\n' ',' <"$DIR/keys"; }
late() { # ms: opens such a window and waits until it is there
    $T keys late "$1" >"$DIR/keys" &
    for _ in $(seq 50); do $M -t get_tree | grep -q '"name":"late"' && break; sleep 0.05; done
}
close_late() {
    $M '[title="^late$"] kill' >/dev/null
    for _ in $(seq 50); do $M -t get_tree | grep -q '"name":"late"' || break; sleep 0.05; done
}
late 1500
$A key a >/dev/null
$A key ctrl+b >/dev/null
check "a window that has not drawn hears no keys" "$(heard)" ""
for _ in $(seq 60); do heard | grep -q 'up Control_L' && break; sleep 0.05; done
check "it gets them with its first picture" "$(heard)" "drawn,focus,key a,up a,key Control_L,key b,up b,up Control_L,"
close_late
late 1500
$A type 'aż' >/dev/null
for _ in $(seq 60); do heard | grep -q 'up zabovedot' && break; sleep 0.05; done
check "text its keymap lacks waits too" "$(heard)" "drawn,focus,key a,up a,key zabovedot,up zabovedot,"
close_late
late 1500
$T keys other >"$DIR/other" &
for _ in $(seq 60); do grep -q focus "$DIR/other" && break; sleep 0.05; done
for _ in $(seq 60); do grep -q drawn "$DIR/keys" && break; sleep 0.05; done
sleep 0.2
check "one that lost the focus before it drew hears nothing" "$(heard)" "drawn,"
$M '[title="^other$"] kill' >/dev/null
for _ in $(seq 60); do heard | grep -q focus && break; sleep 0.05; done
check "until it has it again" "$(heard)" "drawn,focus,"
close_late

foot -T left sh -c 'exec sleep 120' & sleep 0.7
chromium --no-sandbox --test-type --no-first-run "--user-data-dir=$DIR/profile" "file://$DIR/page.html" >/src/target/e2e/browser-chromium.log 2>&1 &
title_is "a page opens" ready
# Chromium 159 forgot a keyboard focus it got before its window's first picture, until the next click.
$A key x >/dev/null
title_is "keys reach a new window without a click" "key x"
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
