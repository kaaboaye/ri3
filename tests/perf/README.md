How quickly ri3 answers, next to the real i3 (release builds, about a minute):

    ./dev cargo build --release --workspace --bins
    ./dev tests/perf/latency.py                        i3 and ri3, with three kinds of windows
    ./dev tests/perf/latency.py --load --clients slow  while other programs keep the processors busy
    ./dev tests/perf/latency.py --size 3840x2160 --clients xfce4,chromium
    ./dev tests/perf/latency.py --before target/old    also a ri3 built earlier (a copy of target/release)
    ./dev tests/perf/latency.py --details --json target/latency.json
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

`--details` keeps watching the framebuffer and adds ri3's `changes` to each result in the JSON file. It asks for
them after the picture settles. Each change starts about `at` ms after the first command (estimated from the IPC
round trip). The other times count from that change: `asked` when ri3 asked the windows, each window's `drew`
when ri3 got its answer, `shown` when the layout was ready and `presented` when its first frame was on screen.
For `open`, `at` includes the time it took the program to announce its window. The framebuffer may still change
after `presented`, for example when a terminal adds its text.

`--backend headless-gpu --only ri3` draws with the GPU. Its memory cannot be watched, so the times are what ri3 says
itself: `ri3-msg -t timings`. That works on any running ri3, also on real hardware, where it includes the wait for the
monitor. `latency.py --here` runs the whole benchmark on the ri3 it is started in.

The virtual machine of `tests/vm` has real display hardware as far as ri3 can tell, but no vblank, except for the
kernel's vkms (see `second_gpu` in `scenarios.py`): that one is good for measuring how long changes wait for the
monitor. Its guest caches `/src`: copy a rebuilt program to a new path before starting it there.

From a key press to the picture on a monitor with a vblank, ri3 on KMS against i3 on a real X server without a
compositor, in that virtual machine (about 15 minutes with the defaults):

    tests/perf/monitor.sh                                             ri3 (target/release) and i3
    tests/perf/monitor.sh --ri3 before=target/old --ri3 after=target/release --repeat 2
    tests/perf/monitor.sh --clients fast --desktops ri3,i3,i3+picom --size 1280x720 --json target/vm/monitor.json

- A keyboard of the test's own (uinput) presses the keys of the same bindings on both, with the windows of
  `latency.py`'s `fast` and `xfce4`, at a random moment within the monitor's refresh. The monitor is vkms at 60 Hz,
  whose driver tells the checksum of every frame it showed.
- The times are until the top, the middle and the bottom row of the monitor show the first change and the finished
  picture. X without a compositor draws into the picture the monitor shows, as on real hardware: a row shows a change
  when scanning reaches it next, with tearing; the test watches that picture to see when X drew. ri3 shows whole
  frames from a vblank on, row after row: a row lower down shows it later, by up to one refresh (16.7 ms) at the
  bottom. That half a refresh on average is what a picture without tearing costs.
- Everybody draws with the processor: ri3 with llvmpipe straight into the monitor's buffers (`RI3_DRM_DEVICE` names
  vkms), Xorg (modesetting, no glamor) into the picture on the monitor, picom with XRender. A real GPU draws faster:
  the smaller the monitor (`--size`), the closer ri3's drawing times are to a GPU's. `ri3-msg -t timings` shows them
  on real hardware (`rendered`).
- The pointer is drawn into the picture on both: vkms needs 60 times longer for a frame with a cursor plane, and as
  long with a gamma table, which `monitor.py` keeps Xorg from setting.
- vkms and virtio-gpu take no asynchronous page flips (`DRM_CAP_ATOMIC_ASYNC_PAGE_FLIP`), so tearing on purpose cannot
  be tried in this machine.

Where ri3 stands (2026-12-18, `--rounds 10`; ms until the first change | the finished picture, medians):

| operation | `latency.py` i3 | `latency.py` ri3 | `monitor.sh` i3 | `monitor.sh` ri3 |
| --- | --- | --- | --- | --- |
| focus | 1.0 \| 1.4 | 1.5 \| 1.8 | 7.6 \| 7.6 | 19.5 \| 22.4 |
| switch tab | 0.4 \| 3.5 | 3.7 \| 3.8 | 9.0 \| 9.4 | 22.4 \| 27.2 |
| switch workspace | 0.4 \| 2.5 | 1.1 \| 2.1 | 7.1 \| 7.1 | 20.8 \| 23.6 |
| resize | 1.1 \| 4.2 | 5.3 \| 6.3 | 12.3 \| 13.7 | 24.5 \| 24.5 |
| open | 13.5 \| 17.8 | 16.3 \| 33.2 | 60.1 \| 64.2 | 55.2 \| 64.5 |

Terminals that draw at once: foot on ri3, xterm on i3; `monitor.sh` until the middle row of the monitor shows it.

- Headless, ri3 shows a frame as soon as it is drawn, like a monitor that tears. A change of focus, tab or workspace
  waits up to half a refresh for the windows to draw their new state (`RI3_FOCUS_WAIT_MS`), so the first frame has
  it: that costs the first change as long as the windows take (foot 0.2–2 ms, xfce4-terminal about 5 ms), and saves the
  finished picture a refresh. Windows that took longer than that are not waited for.
- On the virtual monitor ri3 loses most to i3 waiting for the next vblank, half a refresh on average in the middle of
  the screen, and drawing with llvmpipe (2–5 ms a frame). A frame is drawn as late as it still reaches the next vblank,
  so what windows draw in answer is in it when they are quick enough; with llvmpipe the last moment is about 9 ms before
  the vblank, so that often fails here. With a GPU it should be about 4 ms (the blanking interval, a reserve of 2.5 ms
  and what drawing takes the processor; `RUST_LOG=ri3::frames=debug` shows it).

Resource benchmark: CPU, memory and wakeups of ri3 (release build) in typical situations.

    ./dev cargo build --release --workspace
    ./dev sh -c 'target/release/ri3 --backend headless --headless-outputs 1920x1080 \
        -c /src/tests/e2e/test.config --exec /src/tests/perf/bench.sh 2>/dev/null' | grep -v INFO

Run it on an otherwise idle machine: parallel builds make the CPU numbers noisy. The headless backend composites
on the CPU (pixman), so "animating" numbers measure pixman, not what the GPU does on real hardware.

`cast.sh` measures screen casting (PipeWire, the portal and a consumer included in the setup, not in the numbers):

    ./dev cargo build --release --workspace --bins --examples
    ./dev tests/e2e/with-portal.sh release 1920x1080 /src/tests/perf/cast.sh

`agent.py` measures `ri3-agent mcp` tool calls over stdio against a real nested agent session (no model in between):

    ./dev cargo build --release --workspace --bins
    ./dev tests/perf/agent.py                          p50 and p95 per call, with phase breakdown
    ./dev tests/perf/agent.py --rounds 30 --big-batch  also a 500-action batch
    ./dev tests/perf/agent.py --json target/agent.json

It opens a GTK 3 text window inside a 1280×800 nested session so screenshots have realistic content and actions cause
real redraws. With `RI3_AGENT_TIMINGS` (enabled by default in the script, off in normal runs), `ri3` and `ri3-agent`
record each phase: request receive (`recv`), session connect (`conn`), action execution (`act`), settling (`settl`),
capture (`capt`), image encoding (`enc`), base64 (`b64`), IPC transfer (`ipc`) and MCP response send (`send`).
