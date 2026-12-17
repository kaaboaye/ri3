How quickly ri3 answers, next to the real i3 (release builds, about a minute):

    ./dev cargo build --release --workspace --bins
    ./dev tests/perf/latency.py                        i3 and ri3, with three kinds of windows
    ./dev tests/perf/latency.py --load --clients slow  while other programs keep the processors busy
    ./dev tests/perf/latency.py --size 3840x2160 --clients xfce4,chromium
    ./dev tests/perf/latency.py --before target/old    also a ri3 built earlier (a copy of target/release)
    ./dev tests/perf/latency.py --help

It sends both the same commands over IPC, with the same programs on the screen, and watches the picture change. Each
operation has two times: until something changes at all, and until nothing changes any more.

- i3 runs on Xvfb and ri3 under `ri3-session` on the headless backend. Both draw with the CPU into memory the benchmark
  reads directly (`Xvfb -fbdir`, `RI3_HEADLESS_FRAMEBUFFERS`), so watching costs neither of them anything.
- They run at the same time, each on four processors of its own, so both meet the same conditions. Run it while nothing
  else is busy, or compare only numbers from the same run. With three rounds, p95 is little more than the worst case;
  `--rounds 10` makes it meaningful.
- Not in the numbers: the keyboard, the GPU, and the monitor, which shows a finished picture up to one refresh later
  with either. ri3 draws at most 60 times a second here, as on a monitor; X11 draws at any time.
- The picture is looked at about every 0.5 ms, in every eighth row.
- `fast` compares foot with xterm, because foot needs Wayland. The other programs are the same on both sides.

`--backend headless-gpu --only ri3` draws with the GPU. Its memory cannot be watched, so the times are what ri3 says
itself: `ri3-msg -t timings`. That works on any running ri3, also on real hardware, where it includes the wait for the
monitor. `latency.py --here` runs the whole benchmark on the ri3 it is started in.

The virtual machine of `tests/vm` has real display hardware as far as ri3 can tell, but no vblank, except for the
kernel's vkms (see `second_gpu` in `scenarios.py`): that one is good for measuring how long changes wait for the
monitor. Its guest caches `/src`: copy a rebuilt program to a new path before starting it there.

Resource benchmark: CPU, memory and wakeups of ri3 (release build) in typical situations.

    ./dev cargo build --release --workspace
    ./dev sh -c 'target/release/ri3 --backend headless --headless-outputs 1920x1080 \
        -c /src/tests/e2e/test.config --exec /src/tests/perf/bench.sh 2>/dev/null' | grep -v INFO

Run it on an otherwise idle machine: parallel builds make the CPU numbers noisy. The headless backend composites
on the CPU (pixman), so "animating" numbers measure pixman, not what the GPU does on real hardware.

`cast.sh` measures screen casting (PipeWire, the portal and a consumer included in the setup, not in the numbers):

    ./dev cargo build --release --workspace --bins --examples
    ./dev tests/e2e/with-portal.sh release 1920x1080 /src/tests/perf/cast.sh
