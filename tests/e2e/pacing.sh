#!/bin/sh
# When clients' pictures may come (fifo, commit-timing): Mesa's Vulkan on the CPU (lavapipe) keeps the monitor's pace
# with them, goes on slowly where nobody sees it, and a picture for later comes when it is due. Mesa asks to tear
# (tearing-control) when the app wants its pictures at once; whether ri3 lets it is up to real monitors (tests/vm).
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

# After the output goes quiet, the first commit renders immediately in after_dispatch.
# The queued commit must get its callback without any further input from the client.
set -- $(timeout 4 "$P" fifo quiet)
check "a FIFO wait on an idle output finishes without another event" "${1:-timeout}" shown

if command -v vkcube >/dev/null && [ -f "$VK_ICD_FILENAMES" ]; then
    # Opened on a workspace nobody sees (`assign`), while the one on screen stays empty: nothing visible changes, and
    # still its pictures go on slowly, instead of Mesa waiting in present for ever. First, before any other window was
    # hidden.
    $M 'workspace empty' >/dev/null
    echo 'assign [title="vkcube"] 9' >/src/target/e2e/pacing-extra.config
    $M reload >/dev/null
    WAYLAND_DEBUG=1 timeout 20 vkcube --wsi wayland --c 4 >/dev/null 2>"$DIR/assigned"
    check "one opened on a hidden workspace draws its pictures" "$?" 0
    within "and waited for them there (barriers)" "$(grep -c 'wp_fifo_v1#[0-9]*\.wait_barrier' "$DIR/assigned")" 4 50
    : >/src/target/e2e/pacing-extra.config
    $M reload >/dev/null

    $M 'workspace cube' >/dev/null
    start=$(ms)
    WAYLAND_DEBUG=1 timeout 30 vkcube --wsi wayland --c 120 >/dev/null 2>"$DIR/wayland"
    took=$(($(ms) - start))
    within "Mesa waits for the previous picture (barriers)" "$(grep -c 'wp_fifo_v1#[0-9]*\.wait_barrier' "$DIR/wayland")" 120 1000
    check "and says when its pictures are due" "$(grep -c 'wp_commit_timer_v1#[0-9]*\.set_timestamp' "$DIR/wayland" | sed 's/^[1-9][0-9]*$/yes/')" yes
    within "120 frames at the monitor's 60 Hz (ms, with Vulkan's start)" "$took" 1900 3500

    WAYLAND_DEBUG=1 timeout 30 vkcube --wsi wayland --present_mode 0 --c 30 >/dev/null 2>"$DIR/immediate"
    check "an app that wants its pictures at once asks to tear" "$?$(grep -c 'wp_tearing_control_v1#[0-9]*\.set_presentation_hint(1)' "$DIR/immediate" | sed 's/^[1-9][0-9]*$/ yes/')" "0 yes"

    # Hidden: pictures counted over three seconds once the workspace is away and what Mesa sent ahead is in (that
    # takes a few seconds, one picture a second).
    $M 'workspace hidden-cube' >/dev/null
    WAYLAND_DEBUG=1 timeout 60 vkcube --wsi wayland >/dev/null 2>"$DIR/hidden" &
    cube=$!
    for _ in $(seq 100); do on_screen vkcube && break; sleep 0.05; done
    sleep 0.5
    $M 'workspace cube' >/dev/null
    sleep 6
    before=$(grep -c 'wp_fifo_v1#[0-9]*\.wait_barrier' "$DIR/hidden")
    sleep 3
    after=$(grep -c 'wp_fifo_v1#[0-9]*\.wait_barrier' "$DIR/hidden")
    check "a hidden one goes on" "$(kill -0 $cube 2>/dev/null && echo running)" running
    within "slowly, about one picture a second (barrier waits in 3 s, two per picture)" "$((after - before))" 1 8
    kill $cube
fi

$M 'workspace timed' >/dev/null
set -- $($P timed later 500)
within "a picture for half a second later comes then (ms)" "$3" 450 700

# The callback becomes current after the workspace has gone quiet. No visible frame or FIFO
# barrier will wake the client, and it asks for just this one callback.
timeout 8 "$P" timed hidden-frame 1500 >"$DIR/frame" &
client=$!
for _ in $(seq 100); do on_screen hidden-frame && break; sleep 0.05; done
$M 'workspace visible' >/dev/null
wait "$client"
set -- $(cat "$DIR/frame")
within "a callback committed while hidden arrives (ms)" "${3:-0}" 1450 5000

rm -rf "$DIR"
[ $fails = 0 ] && echo "all checks passed"
$M exit >/dev/null
