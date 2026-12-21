#!/bin/sh
# What one frame of an app costs ri3 and ri3-session: the processor's instructions, counted, not timed, so that a change
# of a few percent shows in one run (the efficiency suite's CPU times move by twice that between runs). See README.md.
#   RI3_PERF=1 ./dev tests/perf/frame_cost.sh                       this build (target/release)
#   RI3_PERF=1 ./dev tests/perf/frame_cost.sh --small               small 16x16 cell updates (typing / cursor / clock)
#   RI3_PERF=1 ./dev tests/perf/frame_cost.sh --small --windows 5   the same with 4 still windows beside it
#   RI3_PERF=1 ./dev tests/perf/frame_cost.sh --before target/old   and another one, the same way, for the difference
#   RI3_PERF=1 ./dev tests/perf/frame_cost.sh --record              where ri3's instructions go (perf record, LBR call
#                                                                   graphs where the processor has them)
# ri3 runs headless under ri3-session (headless-gpu where there is a render node), with a still window beside the app:
# `protocols_client video`, 300 pictures at 30 a second as mpv plays a video with `wlshm` (a moving gradient, a frame
# callback for each and presentation feedback). Instructions of ri3's main thread and of ri3-session, user and kernel,
# per frame, and the turns of ri3's event loop per frame.
set -u
cd /src || exit 1

if [ "${1:-}" = "--inner" ]; then
    # Inside the ri3 being measured (`--exec`).
    out=$2
    client=/src/target/release/examples/protocols_client
    mode=${RI3_FRAME_COST_MODE:-video}
    fps=${RI3_FRAME_COST_FPS:-30}
    count=${RI3_FRAME_COST_COUNT:-300}
    still=${RI3_FRAME_COST_STILL:-1}
    ri3=$(pgrep -o -x ri3)
    session=$(pgrep -o -x ri3-session)
    sleep 0.5
    i=1
    while [ "$i" -le "$still" ]; do
        "$client" alpha "still-$i" 100 >/dev/null 2>&1 &
        i=$((i + 1))
    done
    sleep 0.5
    "$client" "$mode" warm "$fps" 30 >/dev/null
    turns() { "$RI3_FRAME_COST_BIN/ri3-msg" -t frames | sed 's/.*"turns":\([0-9]*\).*/\1/'; }
    before=$(turns)
    if [ -n "${RI3_FRAME_COST_RECORD:-}" ]; then
        graph=dwarf,32768
        perf record -e "$RI3_FRAME_COST_INSTRUCTIONS" -c 10000 --call-graph lbr -o /dev/null -- true 2>/dev/null && graph=lbr
        perf record -q -e "$RI3_FRAME_COST_INSTRUCTIONS" -c 5000 --call-graph "$graph" -t "$ri3" -o "$out.data" \
            -- "$client" "$mode" played "$fps" "$count" >"$out.played" 2>&1
    else
        events="$RI3_FRAME_COST_INSTRUCTIONS,$(echo "$RI3_FRAME_COST_INSTRUCTIONS" | sed 's,/u$,/k,; s,:u$,:k,'),context-switches"
        perf stat -x, --per-thread -e "$events" -t "$ri3,$session" -o "$out.stat" \
            -- "$client" "$mode" played "$fps" "$count" >"$out.played" 2>&1
    fi
    echo "turns $(( $(turns) - before ))" >>"$out.played"
    "$RI3_FRAME_COST_BIN/ri3-msg" exit >/dev/null 2>&1
    exit 0
fi

before_dir=
record=
mode=video
fps=30
count=300
still=1
while [ $# -gt 0 ]; do
    case $1 in
        --before) before_dir=$2; shift 2 ;;
        --record) record=1; shift ;;
        --small) mode=small; shift ;;
        --fps) fps=$2; shift 2 ;;
        --frames) count=$2; shift 2 ;;
        --windows) still=$(( $2 > 1 ? $2 - 1 : 0 )); shift 2 ;;
        *) sed -n '2,10p' "$0"; exit 2 ;;
    esac
done
cargo build -q --release --workspace --bins --examples || exit 1

# On a processor with two kinds of cores, the counters of one kind, and ri3 only on those.
if [ -e /sys/bus/event_source/devices/cpu_core ]; then
    RI3_FRAME_COST_INSTRUCTIONS=cpu_core/instructions/u
    cpus=$(cat /sys/devices/cpu_core/cpus)
else
    RI3_FRAME_COST_INSTRUCTIONS=instructions:u
    cpus=$(cat /sys/devices/system/cpu/online)
fi
export RI3_FRAME_COST_INSTRUCTIONS RI3_FRAME_COST_RECORD=$record
export RI3_FRAME_COST_MODE=$mode RI3_FRAME_COST_FPS=$fps RI3_FRAME_COST_COUNT=$count RI3_FRAME_COST_STILL=$still
backend=headless
[ -e /dev/dri/renderD128 ] && backend=headless-gpu
mkdir -p target/perf

measure() { # BIN_DIR NAME
    out=target/perf/frame-cost-$2
    rm -f "$out".*
    XDG_RUNTIME_DIR=$(mktemp -d /tmp/ri3-frame-cost.XXXXXX) RI3_FRAME_COST_BIN=$1 \
        timeout 120 taskset -c "$cpus" "$1/ri3-session" --backend $backend --headless-outputs 1920x1080 \
        -c /src/tests/e2e/test.config --exec "/src/tests/perf/frame_cost.sh --inner /src/$out" 2>"$out.log"
    frames=$(sed -n 's/^played \([0-9]*\) .*/\1/p' "$out.played")
    turns=$(sed -n 's/^turns //p' "$out.played")
    if [ -z "$frames" ]; then
        echo "$2: the app played nothing (see $out.log)"
        return 1
    fi
    if [ -n "$record" ]; then
        echo "$2: perf report -i $out.data --no-children --comm ri3   ($frames frames, $turns turns)"
        return 0
    fi
    awk -F, -v name="$2" -v frames="$frames" -v turns="$turns" '
        /^#/ || NF < 4 { next }
        { thread = $1; sub(/-[0-9]+$/, "", thread); kind = ($4 ~ /\/u$|:u$/) ? "user" : ($4 ~ /\/k$|:k$/) ? "kernel" : "switches"
          value[thread, kind] = $2 }
        END {
            printf "%-10s per frame: ri3 %6.0f k instructions (kernel %4.0f k), ri3-session %4.0f k (kernel %4.0f k);",
                name, value["ri3", "user"] / frames / 1000, value["ri3", "kernel"] / frames / 1000,
                value["ri3-session", "user"] / frames / 1000, value["ri3-session", "kernel"] / frames / 1000
            printf " %.1f turns, %.1f + %.1f context switches\n", turns / frames, value["ri3", "switches"] / frames,
                value["ri3-session", "switches"] / frames
        }' "$out.stat"
}

[ -n "$before_dir" ] && measure "/src/$before_dir" before
measure /src/target/release this
