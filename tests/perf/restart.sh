#!/usr/bin/env bash
# How long `ri3-msg restart` holds the desktop, in the virtual machine of tests/vm on the udev backend (README.md,
# "Restart"). Builds a release first.
#   tests/perf/restart.sh                                   target/release, both scenarios, 5 restarts each
#   tests/perf/restart.sh --before DIR --repeat 3            an earlier build against target/release, in turns
#   tests/perf/restart.sh --build a=DIR --build b=DIR        any builds (directories with ri3, ri3-session, ri3-msg, …)
#   tests/perf/restart.sh --check                            fail where the monitors lost their picture, a handover ran
#                                                            out of time or the median freeze is above its limit
# One benchmark at a time on this machine (flock), on processors of its own as in suite.sh.
set -euo pipefail

# All of it in a function, which bash reads whole before it runs anything: the script may wait long for the lock.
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
    local image old new
    for image in ri3-vm:docker/vm ri3-vm-perf:docker/vm-perf; do
        old=$(docker image inspect -f '{{.Id}}' "${image%%:*}" 2>/dev/null || true)
        if ! docker build -q -t "${image%%:*}" "${image#*:}" >target/vm/restart-image-build.log 2>&1; then
            [[ -n "${old}" ]] || { cat target/vm/restart-image-build.log >&2; exit 1; }
            echo "could not rebuild ${image%%:*} (tail target/vm/restart-image-build.log), using the one there is" >&2
            continue
        fi
        new=$(docker image inspect -f '{{.Id}}' "${image%%:*}")
        [[ -z "${old}" || "${old}" == "${new}" ]] || docker image rm "${old}" >/dev/null 2>&1 || true
    done

    ./dev cargo build -q --release --workspace --bins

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

    docker run --rm -i --init --cpuset-cpus "${RI3_PERF_CPUS}" --device /dev/kvm --device /dev/dri/renderD128 \
        -v "${PWD}:/src" -e PYTHONDONTWRITEBYTECODE=1 ri3-vm-perf python3 -u tests/perf/restart.py "$@" 2>&1 \
        | tee target/vm/restart.log
    exit "${PIPESTATUS[0]}"
}

main "$@"
