Resource benchmark: CPU, memory and wakeups of ri3 (release build) in typical situations.

    ./dev cargo build --release --workspace
    ./dev sh -c 'target/release/ri3 --backend headless --headless-outputs 1920x1080 \
        -c /src/tests/e2e/test.config --exec /src/tests/perf/bench.sh 2>/dev/null' | grep -v INFO

Run it on an otherwise idle machine: parallel builds make the CPU numbers noisy. The headless backend composites
on the CPU (pixman), so "animating" numbers measure pixman, not what the GPU does on real hardware.

`cast.sh` measures screen casting (PipeWire, the portal and a consumer included in the setup, not in the numbers):

    ./dev cargo build --release --workspace --bins --examples
    ./dev tests/e2e/with-portal.sh release 1920x1080 /src/tests/perf/cast.sh
