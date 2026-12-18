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

## What each operation costs

`latency.py` also counts the work behind each operation (`cpu.py`), so that ri3 cannot be quicker only by using more
cores or by doing more than it has to:

    RI3_PERF=1 ./dev tests/perf/latency.py --clients fast,xfce4 --rounds 10       times and work
    RI3_PERF=1 ./dev tests/perf/latency.py --clients fast,xfce4 --rounds 10 --allocations
    RI3_PERF=1 ./dev tests/perf/latency.py --only ri3 --clients fast --rounds 20 --profile resize,swap
    RI3_PERF=1 ./dev perf report -i target/perf/ri3-fast.data --no-children --comm ri3
    RI3_PERF=1 ./dev tests/perf/latency.py --only ri3 --backend headless-gpu       ri3 drawing with the GPU

Run them like every benchmark here while the machine is quiet, and where other agents measure too, one at a time:
`flock /tmp/claude-1000/ri3-perf.lock env RI3_PERF=1 ./dev …`.

- Each side in two groups: the window manager with its display server (`wm`: i3 and Xvfb; ri3, ri3-session and
  Xwayland when it runs) and its clients (everything else on that desktop: the terminals, their shells, D-Bus). The
  clients are not the same with `fast` (foot, xterm); `xfce4` has the same program on both sides.
- Counted from just before the command until the picture stopped changing (the quiet time after the last change
  included), on every thread, also those that start meanwhile. What the window manager forks counts as its work until
  it execs a program, and from then on as a client.
- The tables: `CPU ms`, CPU time of all threads in user and kernel mode; `M inst`, millions of instructions; `IPC`,
  instructions per cycle; `cores`, the CPU time over the time from the command to the finished picture (1 is one
  core busy all that time); `wakeup`, context switches; `faults`, page faults. Then in thousands: misses of the last
  level cache (`cache`, the processor's own event), of the L1 data cache (`L1`), loads that missed the last level cache
  (`LLC`), instruction fetches that missed L1 (`L1i`), data TLB misses (`TLB`) and mispredicted branches (`branch`).
  The processor counts these in two sets taking turns by round, each small enough for its counters (nothing is
  multiplexed and estimated): each column comes from half the rounds. Instructions and cycles are in both.
- Counting hardly changes the times. Next to the same build as `--before` with `--uncounted before` (and the other way
  round), the counted ri3 was 0.1 ms slower in the median of all operations, first change and finished picture alike;
  `open` about 1 ms, as a new program inherits the counters. `--counters off` for times alone.
- `doing nothing`: each desktop with its windows, `--idle` seconds (4) before the first round, per second, and which
  threads woke up (`woke`).
- Memory: resident and Anonymous (what the programs allocated themselves, as `./health` counts) of each group before
  the first and after the last round. With a constant workload, Anonymous should not grow.
- `--allocations` loads `allocations.c` into every program of both desktops (LD_PRELOAD: i3, Xvfb, ri3 and all
  clients): calls of malloc and its relatives and the bytes asked for. It slows everything down: its times do not
  count, and it is a run of its own. Programs with a malloc of their own (Chromium) are not seen.
- `--profile OPERATION,...` (`all`) runs `perf record` on the window manager and display server of each side during
  those operations only, into `target/perf/DESKTOP-CLIENTS.data`; `--profile-event cache-misses` samples cache misses
  instead of cycles. Programs the window manager starts meanwhile are recorded too: `perf report --comm ri3`. Rust
  frames need the DWARF call graphs it records by default (`--profile-call-graph none` for symbols alone); unwinding
  stops in pixman's assembly. Two perf records side by side (i3 and ri3) have to share what a user may lock for their
  buffers: `--profile-mmap-pages 32` by default, more with `--only ri3` and DWARF (512), or samples get lost.
- `--json` has all of it. Each operation: `work: {wm: {...}, clients: {...}}`, `span` (ms from the command to the
  finished picture), `pixels` (how many changed, estimated from every eighth row) and `events` (the set counted).
  The names, the same in tests/vm: `cpu_ms`, `instructions`, `cycles`, `cache_misses`, `l1_misses`, `llc_misses`,
  `tlb_misses`, `wakeups`, `faults`, `anon_mb`, `allocs`, `alloc_bytes`; also `cache_references`, `l1_loads`,
  `llc_loads`, `l1i_misses`, `branch_misses`, `migrations`, `major_faults`, `rss_mb`, `frees`, and `waited_ms`, how
  long the threads could have run but waited for a processor (foot's twenty render threads wait for each other on
  four processors). Next to `work`, `foreign_ms`: how long other programs ran on the desktop's processors meanwhile, and `foreign`,
  their share of those processors.

Permissions. Docker lets `perf_event_open` through only with `CAP_PERFMON`. `RI3_PERF=1 ./dev …` adds it for that one
command, and `CAP_SYSLOG` so that perf can read the kernel's symbols; `capsh` hands both on to the image's user as
ambient capabilities (the programs measured do not get them). Without `RI3_PERF=1`, CPU time, wakeups and page faults
come from /proc (threads and processes that start and end within one operation are lost there) and the processor's
columns stay empty; `--counters off` counts nothing. Nothing about the host's kernel settings changes.

The running ri3, only reading (on the host, where `perf_event_paranoid` is 2, the processor counts user mode only;
CPU time is complete):

    ./health --counters
    tests/perf/cpu.py --seconds 10 PID...

Not the same on real hardware: headless, both sides draw with the processor (pixman; Xvfb's fb), while ri3 composites
with the GPU on a monitor, so there its drawing costs the processor less than here, and i3 has Xorg draw with the GPU
or the processor (glamor or not). `--backend headless-gpu` counts ri3 drawing through the render node; its times are by
ri3's own account.

Where ri3 stands (2026-12-18, ten runs of `--rounds 10`, medians; millions of instructions, user and kernel mode):

| operation | `fast` i3 + Xvfb | ri3 + ri3-session | `xfce4` i3 + Xvfb | ri3 + ri3-session | `xfce4`, whole desktop: i3 | ri3 |
| --- | --- | --- | --- | --- | --- | --- |
| open | 49.5 | 28.8 | 70.8 | 36.2 | 377 | 591 |
| close | 35.7 | 20.5 | 53.0 | 24.2 | 106 | 117 |
| resize | 30.3 | 15.7 | 49.3 | 22.5 | 99 | 107 |
| swap | 12.8 | 9.9 | 6.6 | 10.8 | 7 | 11 |
| focus | 2.7 | 1.7 | 29.1 | 16.9 | 50 | 66 |
| to tabs | 35.4 | 16.7 | 77.7 | 25.0 | 150 | 134 |
| switch tab | 18.7 | 11.0 | 54.7 | 31.7 | 95 | 119 |
| switch workspace | 18.9 | 11.6 | 68.9 | 25.1 | 104 | 92 |
| send away | 21.1 | 15.7 | 71.2 | 23.2 | 147 | 109 |

- ri3 with ri3-session does about half the work of i3 with Xvfb for the same operation and takes 0.1 to 0.3 cores
  (i3 and Xvfb 0.4 to 0.9): it is not quicker by using more cores. Only swapping two xfce4-terminals costs it more.
- The whole desktop with the same program (`xfce4`) does 10 to 30 % more under ri3: GTK draws on X11 through the
  X server (XRender in Xvfb counts as i3's), and on Wayland it takes a new shared memory buffer for nearly every frame,
  because ri3 holds the last one until the next commit: 2000 to 4000 page faults an operation (on i3 under 100), the
  same with the GPU. foot does the same (990 a focus change).
- Where ri3's work goes (`--profile`): a quarter in pixman compositing with OVER (opaque windows could be copied, 5
  times fewer instructions), a fifth in the kernel mapping clients' new buffers and, in smithay's "Shm dropping"
  thread, unmapping and freeing them; ri3-session passes everything on (7 %). Where i3 and Xvfb's goes: the X server
  paints window backgrounds the clients paint over, clears new pixmaps (i3's frames, 8.5 MB a resize) and copies.
- Drawing with the GPU (`--backend headless-gpu`) ri3 executes 30 to 85 % fewer instructions but needs about as much
  CPU time or more (the GL driver).
- Doing nothing, i3 and Xvfb never wake up. ri3 wakes 1.5 times a second (a 1 Hz timer for windows on hidden
  workspaces' frame callbacks, `frames.rs`, armed while any window is hidden, and ri3-session's ping every 5 s);
  ri3-session as often.
- Allocations: ri3 allocates as often as i3 and Xvfb together but far fewer bytes (100 to 300 kB an operation against
  8 to 57 MB of pixmaps); more often for switching workspaces (2300 against 640), sending a window away (2400 against
  840) and switching tabs (1400 against 710). A third of them build the JSON of IPC events (`Tree::dump_node` into
  `serde_json::Value`), also when no client subscribed; `Tree::fullscreen_con` allocates on each call. heaptrack
  (in the image) shows where: run ri3 under `heaptrack -o FILE` and end it with `ri3-msg exit`, then
  `heaptrack_print -f FILE.zst | c++filt`.

## A standing check

    RI3_PERF=1 ./dev tests/perf/latency.py --clients fast,xfce4 --rounds 10 --check tests/perf/baseline.json

exits with 1 if ri3 regressed (`baseline.py`). For each operation it compares the medians of the first change and the
finished picture, ri3's CPU time, instructions and wakeups, the clients' instructions (what they do because of ri3)
and, doing nothing, ri3's CPU time, instructions and wakeups. Something regressed if it is over the baseline by more
than its limit (`LIMITS`), and also over the baseline scaled by how i3 did in the same run, so that a busy machine,
which slows both, does not count. Times count only from rounds in which other programs took at most a tenth of the desktop's
processors (`foreign`); an operation with fewer than four such rounds has its times left out, and the check says so.
The limits were set so that ten runs of `main` next to other agents' work all passed, each against a baseline of the
other nine; they notice ri3 doing a fifth more work for an operation, five more wakeups a second when idle, or taking a
third longer plus 2 ms, not less (2026-12-18). Budgets (`BUDGETS`) are what an operation has to cost at most whatever i3 does, from
what it needs: a budget the baseline kept has to be kept; `baseline.py budgets RUN.json` lists the rest.

The budgets go by what pixman needs on this machine's performance cores for a 1920x1080 picture: 1.6 M instructions
to copy it (SRC, 0.8 a pixel), 8.9 M to put it over another one when it is opaque (OVER, 4.3 a pixel), 22.8 M when it
is translucent (11 a pixel). smithay's pixman renderer uses OVER for every buffer with an alpha channel, opaque or not.

Run it before merging anything that changes rendering, layouts, how ri3 answers clients, ri3-session or smithay, and
after `./update` when in doubt. One run takes about five minutes. A new baseline after a change that is meant to cost
more or less (several runs make it steadier):

    RI3_PERF=1 ./dev tests/perf/latency.py --clients fast,xfce4 --rounds 10 --json target/run-1.json    (and -2, -3)
    ./dev tests/perf/baseline.py write tests/perf/baseline.json target/run-*.json --made "what and when"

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
real redraws. With `RI3_AGENT_TIMINGS_FILE` (a path set by the script, unset in normal runs), `ri3` and `ri3-agent`
record each phase: request receive (`recv`), session connect (`conn`), action execution (`act`), settling (`settl`),
capture (`capt`), image encoding (`enc`), base64 (`b64`), IPC transfer (`ipc`) and MCP response send (`send`).
