#!/usr/bin/env bash
# Runs ri3 on the (virtual) hardware of a virtual machine and checks what its monitors show. See README.md.
#   tests/vm/run.sh [NAME…]          all scenarios, or these ones
#   RI3_VM_PROGRAM=ri3-session tests/vm/run.sh [NAME…]    the same with ri3 under ri3-session
#   tests/vm/run.sh start            boot a VM that stays up; then, from another terminal:
#   tests/vm/run.sh vm COMMAND …     control it (see vm.py), e.g. `vm sh -r dmesg`, `vm type 'ls\n'`
#   tests/vm/run.sh vm shot target/vm/now.png
# RI3_VM_NAME names that VM, to keep several at a time (default ri3-vm-manual).
set -euo pipefail
cd "$(dirname "$0")/../.."

name="${RI3_VM_NAME:-ri3-vm-manual}"
if [[ "${1:-}" == "vm" ]]; then
    exec docker exec "${name}" tests/vm/vm.py "${@:2}"
fi

docker image inspect ri3-dev >/dev/null 2>&1 || ./dev build-image
old=$(docker image inspect -f '{{.Id}}' ri3-vm 2>/dev/null || true)
docker build -q -t ri3-vm docker/vm >/dev/null
new=$(docker image inspect -f '{{.Id}}' ri3-vm)
[[ -z "${old}" || "${old}" == "${new}" ]] || docker image rm "${old}" >/dev/null 2>&1 || true

./dev cargo build -q --workspace --bins --examples
mkdir -p target/vm

# KVM is all QEMU needs from the host; the render node lets the guest's virtual GPU draw with the real one.
args=(--rm -i --init --device /dev/kvm --device /dev/dri/renderD128 -v "${PWD}:/src" -e PYTHONDONTWRITEBYTECODE=1 -e RI3_VM_PROGRAM)
if [[ "${1:-}" == "start" ]]; then
    exec docker run "${args[@]}" --name "${name}" ri3-vm tests/vm/vm.py start
fi
exec docker run "${args[@]}" ri3-vm tests/vm/scenarios.py "$@"
