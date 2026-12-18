#!/bin/bash
# What screen casting a window group costs, run through tests/e2e/with-portal.sh (see tests/perf/README.md).
# The group is the left half of the output, tabbed. With RI3_E2E_BACKEND=headless-gpu the GPU draws, as on real
# hardware, and frames stay on it; CAST_CLIENT=--memfd makes the consumer ask for shared memory instead.
set -u
M=$BIN/ri3-msg
RI3=$(pgrep -o -x ri3)
HZ=$(getconf CLK_TCK)
work=$(mktemp -d)

ticks() { cat /proc/"$RI3"/task/*/stat | awk '{s += $14 + $15} END {print s}'; }
switches() { cat /proc/"$RI3"/task/*/status | awk '/ctxt_switches/ {s += $2} END {print s}'; }
private_mb() { awk '/^[0-9a-f]+-[0-9a-f]+ / {shared = substr($2, 4, 1) == "s"} /^Private_(Clean|Dirty):/ && !shared {s += $2} END {printf "%.1f", s / 1024}' "/proc/$RI3/smaps"; }
frames() { $M -t screencast | jq '[.casts[].frames] | add // 0'; }
report() { # label: CPU, wakeups and frames over 5 s, all threads
    f=$(frames); w=$(switches); t=$(ticks)
    sleep 5
    t=$(($(ticks) - t)); w=$(($(switches) - w)); f=$(($(frames) - f))
    printf '%-44s cpu %5s%%  wakeups/s %4s  frames/s %3s  private %5s MB\n' "$1" \
        "$(awk -v t=$t -v hz="$HZ" 'BEGIN {printf "%.1f", t * 100 / hz / 5}')" $((w / 5)) $((f / 5)) "$(private_mb)"
}

foot -T a sh -c "sleep 600" 2>/dev/null & sleep 0.7
$M -q 'split h; layout tabbed'
foot -T b sh -c "sleep 600" 2>/dev/null & sleep 0.7
$M -q 'focus parent'
foot -T c sh -c "sleep 600" 2>/dev/null & sleep 0.7
$M -q 'focus left'
sleep 2
report "no cast"

mkfifo "$work/cmd"
dmabuf=
[ "${RI3_E2E_BACKEND:-headless}" = headless-gpu ] && [ "${CAST_CLIENT:-}" != --memfd ] && dmabuf=--dmabuf
"$BIN/examples/screencast_client" $dmabuf --types 2 --out "$work" <"$work/cmd" >"$work/out" 2>/dev/null &
exec 3>"$work/cmd"
until $M -t screencast | jq -e '.picker' >/dev/null; do sleep 0.1; done
group=$($M -t screencast | jq -r '.picker.candidates[] | select(.kind == "group") | .hint')
$M -t screencast "{\"action\":\"pick\",\"hint\":\"$group\"}" >/dev/null
sleep 3
report "casting a static group"
$M -q 'focus child'
if [ "${RI3_E2E_BACKEND:-headless}" = headless-gpu ]; then animate=weston-simple-egl; else animate=weston-simple-shm; fi
$animate >/dev/null 2>&1 &
animation=$!
sleep 1.5
report "casting a 60 fps animation ($animate)"
$M -q 'workspace 2'
sleep 0.5
report "the same on a hidden workspace"
echo quit >&3
sleep 1.5
report "the same, cast closed"
$M -q 'workspace 1'
sleep 0.5
report "animation visible, no cast"
kill $animation
sleep 2
report "idle after casting"
rm -rf "$work"
