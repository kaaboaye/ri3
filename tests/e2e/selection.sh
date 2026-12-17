#!/bin/sh
# Windows of one size float, also when they tell their size only with their first picture (GTK 4). With
# `primary_selection disabled` apps do not get the primary selection at all, and selecting text in GTK 3 still works.
M=/src/target/debug/ri3-msg
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
node() { # title: floating state and size of its window
    $M -t get_tree | python3 -c "
import json, sys
def f(n): return n if n.get('name') == sys.argv[1] else next(filter(None, map(f, n['nodes'] + n['floating_nodes'])), None)
n = f(json.load(sys.stdin))
print(n and f\"{n['floating']} {n['window_rect']['width']}x{n['window_rect']['height']}\")" "$1"
}
wait_for() { for _ in $(seq 50); do [ "$(eval "$1")" = "$2" ] && return; sleep 0.1; done; }

foot -T tiled sh -c 'exec sleep 60' & sleep 0.7
/src/target/debug/examples/test_client fixed fixedwin &
wait_for 'node fixedwin' "auto_on 620x240"
check "a window of one size floats at that size" "$(node fixedwin)" "auto_on 620x240"
check "the other one has the screen" "$(node tiled | cut -d' ' -f2)" "1276x696"

globals() { wayland-info 2>/dev/null | grep -c zwp_primary_selection_device_manager_v1; }
check "with primary_selection disabled apps do not get it" "$(globals)" 0
printf 'primary_selection enabled\n' >/src/target/e2e/selection-extra.config
$M reload >/dev/null
check "after it is enabled they do" "$(globals)" 1
: >/src/target/e2e/selection-extra.config
$M reload >/dev/null
check "and not after it is disabled again" "$(globals)" 0

# GTK 3 drops its selection when it is taken away: text selected in an entry has to stay selected, so it can be copied.
check "text stays selected in GTK 3" "$(python3 /src/tests/e2e/select_gtk.py 2>/dev/null)" selected
echo "== $fails failures"
$M exit >/dev/null
