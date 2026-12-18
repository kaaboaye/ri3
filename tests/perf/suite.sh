#!/usr/bin/env bash
# The efficiency suite: everyday workloads on ri3 and on i3 with Xorg in the virtual machine of tests/vm, what they cost,
# and limits against i3, against what the work needs and against the last good run. See README.md.
#   tests/perf/suite.sh --quick --check          after a change to drawing, input or frame timing (about 3 minutes)
#   tests/perf/suite.sh --check                  every day on main (about 25 minutes)
#   tests/perf/suite.sh --update-baseline        make this run the baseline (tests/perf/suite-baseline.json)
#   tests/perf/suite.sh --only pointer-across-1000,idle --desktops ri3,i3 --repeat 2
# One benchmark at a time on this machine (flock): two would measure each other. The VM gets processors of their own
# (RI3_PERF_CPUS, by default the threads of the fastest cores but the first core, at most eight), as far as the host
# lets it.
set -euo pipefail

# All of it in a function, which bash reads whole before it runs anything: the script may wait long for the lock, and
# somebody may change this file meanwhile.
main() {
    cd "$(dirname "$0")/../.."

    local lock=/tmp/claude-1000/ri3-perf.lock
    mkdir -p "$(dirname "${lock}")"
    exec 9>"${lock}"
    if ! flock -n 9; then
        echo "another benchmark runs; waiting for it" >&2
        flock 9
    fi

    mkdir -p target/vm
    docker image inspect ri3-dev >/dev/null 2>&1 || ./dev build-image
    # Other worktrees build these images from their own Dockerfiles too. If the mirrors cannot give what a rebuild
    # needs, the image there is good enough: the guest only runs the programs ri3 is compared with.
    local image old new
    for image in ri3-vm:docker/vm ri3-vm-perf:docker/vm-perf; do
        old=$(docker image inspect -f '{{.Id}}' "${image%%:*}" 2>/dev/null || true)
        if ! docker build -q -t "${image%%:*}" "${image#*:}" >target/vm/suite-image-build.log 2>&1; then
            [[ -n "${old}" ]] || { cat target/vm/suite-image-build.log >&2; exit 1; }
            echo "could not rebuild ${image%%:*} (tail target/vm/suite-image-build.log), using the one there is" >&2
            continue
        fi
        new=$(docker image inspect -f '{{.Id}}' "${image%%:*}")
        [[ -z "${old}" || "${old}" == "${new}" ]] || docker image rm "${old}" >/dev/null 2>&1 || true
    done

    ./dev cargo build -q --release --workspace --bins --examples

    # The fastest cores (on hybrid processors the others are much slower), but not the first one, which gets more
    # interrupts.
    if [[ -z "${RI3_PERF_CPUS:-}" ]]; then
        local fastest dir cpu cpus=()
        fastest=$(cat /sys/devices/system/cpu/cpu*/cpufreq/cpuinfo_max_freq 2>/dev/null | sort -n | tail -1 || true)
        for dir in /sys/devices/system/cpu/cpu[0-9]*; do
            cpu=${dir##*cpu}
            [[ "${cpu}" == 0 || "${cpu}" == 1 ]] && continue
            [[ -z "${fastest}" || "$(cat "${dir}/cpufreq/cpuinfo_max_freq" 2>/dev/null)" == "${fastest}" ]] && cpus+=("${cpu}")
        done
        RI3_PERF_CPUS=$(printf '%s\n' "${cpus[@]}" | sort -n | head -8 | paste -sd,)
    fi

    # What it printed also goes to target/vm/suite.log, the numbers to target/vm/suite.json.
    docker run --rm -i --init --cpuset-cpus "${RI3_PERF_CPUS}" --device /dev/kvm --device /dev/dri/renderD128 \
        -v "${PWD}:/src" -e PYTHONDONTWRITEBYTECODE=1 ri3-vm-perf tests/perf/suite.py "$@" 2>&1 \
        | tee target/vm/suite.log
    exit "${PIPESTATUS[0]}"
}

main "$@"
