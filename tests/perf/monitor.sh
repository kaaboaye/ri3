#!/usr/bin/env bash
# From a key press to the picture on a monitor with a vblank: ri3 on KMS against i3 on Xorg without a compositor (or
# with picom), in the virtual machine of tests/vm. See README.md.
#   tests/perf/monitor.sh [--rounds N] [--repeat N] [--clients fast,xfce4] [--desktops ri3,i3,i3+picom] [--size WxH]
#   tests/perf/monitor.sh --ri3 before=target/old --ri3 after=target/release --repeat 2
#   tests/perf/monitor.sh --ri3 wait=target/release --ri3 'immediate=target/release:immediate_resize enabled'
set -euo pipefail
cd "$(dirname "$0")/../.."

docker image inspect ri3-dev >/dev/null 2>&1 || ./dev build-image
for image in ri3-vm:docker/vm ri3-vm-perf:docker/vm-perf; do
    old=$(docker image inspect -f '{{.Id}}' "${image%%:*}" 2>/dev/null || true)
    docker build -q -t "${image%%:*}" "${image#*:}" >/dev/null
    new=$(docker image inspect -f '{{.Id}}' "${image%%:*}")
    [[ -z "${old}" || "${old}" == "${new}" ]] || docker image rm "${old}" >/dev/null 2>&1 || true
done

./dev cargo build -q --release --workspace --bins
mkdir -p target/vm
exec docker run --rm -i --init --device /dev/kvm --device /dev/dri/renderD128 -v "${PWD}:/src" \
    -e PYTHONDONTWRITEBYTECODE=1 ri3-vm-perf tests/perf/monitor.py "$@"
