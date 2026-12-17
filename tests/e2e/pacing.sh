#!/bin/sh
# When clients' pictures may come (fifo, commit-timing): Mesa's Vulkan on the CPU (lavapipe) keeps the monitor's pace
# with them, goes on slowly where nobody sees it, and a picture for later comes when it is due.
M=/src/target/debug/ri3-msg
P=/src/target/debug/examples/protocols_client
DIR=$(mktemp -d /tmp/ri3-pacing.XXXXXX)
export VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
within() { # description value low high
    if [ "$2" -ge "$3" ] && [ "$2" -le "$4" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got $2, want $3 to $4"; fails=$((fails + 1)); fi
}
ms() { echo $(($(date +%s%N) / 1000000)); }
on_screen() { $M -t get_tree | grep -q "\"name\":\"$1\""; }

if command -v vkcube >/dev/null && [ -f "$VK_ICD_FILENAMES" ]; then
    $M 'workspace cube' >/dev/null
    start=$(ms)
    WAYLAND_DEBUG=1 timeout 30 vkcube --wsi wayland --c 120 >/dev/null 2>"$DIR/wayland"
    took=$(($(ms) - start))
    within "Mesa waits for the previous picture (barriers)" "$(grep -c 'wp_fifo_v1#[0-9]*\.wait_barrier' "$DIR/wayland")" 120 1000
    check "and says when its pictures are due" "$(grep -c 'wp_commit_timer_v1#[0-9]*\.set_timestamp' "$DIR/wayland" | sed 's/^[1-9][0-9]*$/yes/')" yes
    within "120 frames at the monitor's 60 Hz (ms, with Vulkan's start)" "$took" 1900 3500

    $M 'workspace hidden-cube' >/dev/null
    start=$(ms)
    # Mesa sends five pictures ahead; some may be shown before the workspace is away.
    timeout 40 vkcube --wsi wayland --c 14 >/dev/null 2>&1 &
    cube=$!
    for _ in $(seq 100); do on_screen vkcube && break; sleep 0.05; done
    $M 'workspace cube' >/dev/null
    wait $cube
    check "a hidden one goes on" "$?" 0
    within "slowly, about one picture a second (ms)" "$(($(ms) - start))" 3000 25000
fi

$M 'workspace timed' >/dev/null
set -- $($P timed later 500)
within "a picture for half a second later comes then (ms)" "$3" 450 700

rm -rf "$DIR"
[ $fails = 0 ] && echo "all checks passed"
$M exit >/dev/null
