#!/bin/sh
# Everything that has to pass before a commit, side by side: unit tests, clippy and the e2e scenarios.
# Usage (from the repository root): ./dev tests/check.sh
cd /src || exit 1
cargo build -q --workspace --bins --examples --tests || exit 1
mkdir -p target/e2e
tests/e2e/run-all.sh >target/e2e/run-all.out 2>&1 &
cargo test -q --workspace >target/e2e/unit.out 2>&1 &
cargo clippy -q --workspace --all-targets -- -D warnings 2>&1 | grep -E '^(error|warning)|-->' | head -40
wait
if ! python3 tests/fuzz/wayland.py --replay tests/fuzz/cases/wayland/*.json --repeat 3 >target/e2e/wayland-fuzz.out 2>&1 ||
   ! python3 tests/fuzz/wayland.py --security >>target/e2e/wayland-fuzz.out 2>&1 ||
   ! python3 tests/fuzz/wayland.py --security --xwayland >>target/e2e/wayland-fuzz.out 2>&1 ||
   ! python3 tests/fuzz/wayland.py --fd-cases >>target/e2e/wayland-fuzz.out 2>&1; then
    cat target/e2e/wayland-fuzz.out
    exit 1
fi
echo 'Wayland protocol regressions passed'
if ! python3 tests/fuzz/x11_clients.py --replay tests/fuzz/cases/x11/*.json --repeat 3 >target/e2e/x11-fuzz.out 2>&1; then
    cat target/e2e/x11-fuzz.out
    exit 1
fi
echo 'X11 client regressions passed'
if ! python3 tests/fuzz/x11_transfers.py >target/e2e/x11-transfers.out 2>&1; then
    cat target/e2e/x11-transfers.out
    exit 1
fi
cat target/e2e/x11-transfers.out
grep -E 'FAILED|panicked|^error' target/e2e/unit.out
awk '/test result: ok/ { n += $4 } END { print "unit tests passed:", n }' target/e2e/unit.out
grep -E '^FAIL|failure\(s\)|fails|exited with [^0]|^=====.*(failed|panics)|all scenarios' target/e2e/run-all.out
