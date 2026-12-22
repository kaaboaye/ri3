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
  with either. ri3 draws at most 60 times a second here, as on a monitor, except for the first frames that answer a
  command, which it shows at once, as it may tear for them on a monitor (`tearing_on_input`); X11 draws at any time.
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
monitor. `latency.py --here` runs the whole benchmark on the ri3 it is started in. A window counts as drawn there with
its first commit of the new size, finished or not: an X11 window without `_NET_WM_SYNC_REQUEST` (xterm) whose commits
are let through before it has drawn commits its background first and its text a frame later, and looks quicker in these
times than with a hold long enough (2026-12-22: xterm resize 5.6 → 3.8 ms with commits let through 1.5 ms after its
`ConfigureNotify`, where 7 % of them were half drawn). How much a change of that hold costs in pictures shows in
`tests/visual` (CPU) and in how often such a window commits again right after its answer.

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

Where ri3 stands (`latency.py` 2026-12-21, three clean runs of `--rounds 10`, and `monitor.sh` 2026-12-21, `--rounds 5
--repeat 2`; ms until the first change | the finished picture, medians):

| operation | `latency.py` i3 | `latency.py` ri3 | `monitor.sh` i3 | `monitor.sh` ri3 |
| --- | --- | --- | --- | --- |
| focus | 1.1 \| 1.5 | 1.2 \| 1.2 | 7.3 \| 9.0 | 19.4 \| 21.9 |
| switch tab | 0.4 \| 3.5 | 1.7 \| 1.7 | 13.2 \| 13.2 | 17.4 \| 29.2 |
| switch workspace | 0.4 \| 2.5 | 1.2 \| 1.5 | 8.8 \| 10.9 | 17.6 \| 28.1 |
| resize | 1.2 \| 4.3 | 6.6 \| 7.3 | 10.0 \| 10.0 | 21.3 \| 21.3 |
| open | 14.0 \| 18.3 | 19.1 \| 20.5 | 53.7 \| 68.6 | 55.3 \| 71.6 |

Terminals that draw at once: foot on ri3, xterm on i3; `monitor.sh` until the middle row of the monitor shows it.
With `immediate_resize enabled` (`--ri3-config`), `latency.py` ri3 shows a layout that resizes windows first in
0.4–1.5 ms, the finished picture as without it or up to 4 ms later (2026-12-20, 10 rounds, same run: xterm resize
+2.3, Chromium to tabs +4.1). On the virtual monitor (`monitor.sh --ri3 'immediate=target/release:immediate_resize
enabled'`, 2026-12-20) the first change came 1.7 ms (foot) and 4 ms (xfce4-terminal) earlier on average, the finished
picture 5 ms later (foot 22.7 -> 28.0 ms in the middle of the monitor, xfce4-terminal 36.5 -> 41.9): the frame in
between takes a vblank, and drawing it, with llvmpipe here, keeps the processors from the windows that draw their new
size. That is why layouts wait for their windows by default. Where the finished picture's time goes then (`--details`):
after ri3 asked, foot commits its new size in 5–6 ms (a new shared memory pool and a full redraw), gtk3-demo in 6–11
ms, xfce4-terminal in 7–10 ms; ri3 takes 1–2 ms more to apply the commits it held back, copy and composite them with
the processor. On i3, xterm redraws into its window in the X server in about 3 ms.

- Headless, ri3 shows a frame as soon as it is drawn, like a monitor that tears. A change of focus, tab or workspace
  waits up to half a refresh for the windows to draw their new state (`RI3_FOCUS_WAIT_MS`), so the first frame has
  it: that costs the first change as long as the windows take (foot 0.2–2 ms, xfce4-terminal about 5 ms), and saves a
  second frame. Windows that took longer than that are not waited for; their answers come together in one frame after
  the first. The frames that answer a command are shown at once (`tearing_on_input`), as on a monitor that tears.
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
- `doing nothing`: each desktop with its windows, `--idle` seconds (10) before the first round, per second, and which
  threads woke up (`woke`). The sample starts 3 s after the windows open so hidden clients have time to
  receive a frame callback and finish drawing. If xfce4-terminal still wakes up, the benchmark takes one more
  full interval and always checks that second sample. The first is printed and kept under `startup` in the JSON.
  Activity of the window manager alone never triggers a retry.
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

Where ri3 stands (2026-12-21, `main` at `31d511d`, three clean runs of `--rounds 10`, medians;
millions of instructions, user and kernel mode; in brackets the 2026-12-19 baseline after `release_shm`, before SRC
opaque copies and the 2026-12-21 speedups):

| operation | `fast` i3 + Xvfb | ri3 + ri3-session | `xfce4` i3 + Xvfb | ri3 + ri3-session | `xfce4`, whole desktop: i3 | ri3 |
| --- | --- | --- | --- | --- | --- | --- |
| open | 49.7 | 19.5 (32.8) | 70.9 | 38.7 (31.7) | 377 | 581 (537) |
| close | 35.6 | 11.3 (22.0) | 52.9 | 19.6 (20.8) | 105 | 100 (102) |
| resize | 30.3 | 10.3 (17.6) | 49.4 | 19.5 (19.2) | 100 | 91 (91) |
| swap | 12.9 | 2.4 (9.8) | 6.2 | 10.3 (10.7) | 6 | 10 (11) |
| focus | 2.7 | 1.0 (1.6) | 29.1 | 12.2 (12.7) | 50 | 50 (50) |
| to tabs | 33.4 | 14.7 (24.3) | 70.4 | 25.6 (24.8) | 140 | 123 (128) |
| switch tab | 19.0 | 2.6 (10.0) | 54.7 | 13.7 (13.9) | 95 | 79 (79) |
| switch workspace | 18.8 | 2.7 (10.2) | 68.6 | 13.0 (13.5) | 104 | 64 (64) |
| send away | 21.4 | 13.1 (16.2) | 68.9 | 17.2 (18.3) | 131 | 90 (90) |

- ri3 with ri3-session does about half the work of i3 with Xvfb for the same operation and takes 0.1 to 0.3 cores
  (i3 and Xvfb 0.4 to 0.9): it is not quicker by using more cores. Only swapping two xfce4-terminals costs it more.
- The whole desktop with the same program (`xfce4`) does as much as under i3 or less, but for opening a window. Until
  2026-12-19 it did 10 to 30 % more: ri3 held a client's shared memory buffer until the next one came, and GTK 3, which
  draws a frame only into a buffer it got back, took a new buffer with a pool of its own for nearly every frame (2000
  to 4000 page faults an operation, on i3 under 100; a quarter of xfce4-terminal's instructions in the kernel; the
  same with the GPU); foot took a second buffer now and then (990 page faults). ri3 now copies what a client changed
  at its commit and gives the buffer back (`backend::release_shm`, as weston, wlroots and mutter do), also for windows
  nobody sees: held, a window that draws while hidden takes new memory for each picture. What is left is where the
  drawing is done: on X11 in the X server (XRender in Xvfb counts as i3's), on Wayland in the client, and a window of a
  new size needs a new buffer (GTK 3 takes a pool for each, 2000 page faults for two windows).
- Opening a window costs the whole desktop half again as much as on i3. The `xfce4-terminal -x` that hands the new
  window to the running one runs `gtk_init`, which on Wayland loads the whole cursor theme (`wl_cursor_theme_load`),
  GTK's CSS theme and an XKB keymap of its own: 210 M cycles against 100 M on X11, where GTK does that later or not at
  all. None of it depends on what ri3 sends: one configure for each window, the new one with its tile size at once.
- Where ri3's work goes (`--profile`): a quarter was pixman compositing with OVER until 2026-12-19, when ri3's smithay
  started to copy (SRC) what a window says is opaque instead of blending it: in the same run with the counters, foot's
  switch tab 10.1 → 3.0 M instructions, switch workspace 10.3 → 3.3, swap 9.8 → 2.8, resize 17.4 → 10.6, open 30.8 →
  21.3; xfce4-terminal, which does not say its window is opaque, unchanged. ri3-session passes everything on (7 %). Drawing with the processor, ri3 copies what a
  client changed into an image of its own before it gives the buffer back (pixman's SRC, 0.8 instructions a pixel):
  a window of a new size costs a copy of all of it, which is why ri3 does 2 to 4 M more to open, close and resize foot
  (and 1 to 2 ms more CPU time); it holds one image per window (about 26 MB more for the three windows here). With
  the GPU that copy is the upload into a texture, which ri3 did before as well. Where i3 and Xvfb's goes: the X server
  paints window backgrounds the clients paint over, clears new pixmaps (i3's frames, 8.5 MB a resize) and copies.
- Drawing with the GPU (`--backend headless-gpu`) ri3 executes 30 to 85 % fewer instructions but needs about as much
  CPU time or more (the GL driver).
- Doing nothing, i3 and Xvfb never woke up. Those runs predate the change to `frames.rs`: hidden windows now
  get a one-shot timer only for outstanding frame callbacks or FIFO barriers. The event-loop watchdog sleeps
  between turns. After 3 s in one turn it asks ri3-session to ping ri3. SIGCHLD reports a stopped compositor
  even if the watchdog itself stopped. The keeper gives ri3 10 s to answer and uses pidfd for exits.
  An older keeper or compositor, or one without a working watchdog, still uses the 5 s ping.
  In separate 20 s headless runs (five foot windows and one xterm on three workspaces, static status),
  ri3 and ri3-session together went from 1.65 switches/s with the hidden-window timer to 0.60 with only
  the periodic ping and then to zero. CPU time fell from 0.135 to 0.026 to 0 ms/s
  (`/proc/PID/task/TID/schedstat`). Xwayland and ri3-bar never woke up. With i3status writing every second
  (`tests/e2e/bar.config`), ri3-bar took 0.31 ms CPU/s and switched 3 times/s.
- Allocations: ri3 allocates as often as i3 and Xvfb together but far fewer bytes (100 to 300 kB an operation against
  8 to 57 MB of pixmaps); more often for switching workspaces (2300 against 640), sending a window away (2400 against
  840) and switching tabs (1400 against 710). That was measured before IPC events were built only for the types somebody
  subscribed to (`Tree::set_event_mask`, b143b52): a third of the allocations built the JSON of IPC events then, also
  when no client subscribed, and `Tree::fullscreen_con` allocated on each call. heaptrack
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
other nine; they notice ri3 doing a fifth more work for an operation or taking a third longer plus 2 ms (2026-12-18).
The baseline now comes from three clean runs on `main` at `31d511d` (2026-12-21; `wm.allocs` kept from the earlier
baseline): `fast/swap`, `fast/switch tab` and `fast/switch workspace` are now under their 4 M instruction budgets
(2.4–2.7 M), `fast/open` finished picture fell from 35.0 to 20.5 ms, and `xfce4` resizes/closes/splits fell from 24–28
ms to 9–12 ms because follow-up frames after a layout change are shown immediately instead of a refresh later. Only
`fast/resize` (10.5 M) stays over its 4 M budget. `TWO_FRAMES` in `baseline.py` still allows `xfce4/switch tab` and
`xfce4/switch workspace` a second frame on a busy machine when xfce4-terminal misses the focus wait. For `fast` and
`xfce4`, the idle wakeup budget applies even to older baselines that exceeded it. The default ten seconds allow three
switches for late client activity. Even the old watchdog alone (six switches in ten seconds) would exceed the 0.3
switches/s limit. Budgets (`BUDGETS`) are what an operation has to cost at most whatever i3 does, from what it needs: a
budget the baseline kept has to be kept; `baseline.py budgets RUN.json` lists the rest.

The budgets go by what pixman needs on this machine's performance cores for a 1920x1080 picture: 1.6 M instructions
to copy it (SRC, 0.8 a pixel), 8.9 M to put it over another one when it is opaque (OVER, 4.3 a pixel), 22.8 M when it
is translucent (11 a pixel). ri3's smithay copies with SRC what a window says is opaque (its opaque region, or a buffer
without alpha) and drawn pixel for pixel, and blends the rest with OVER.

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
    ./dev tests/perf/agent.py --browser                the same calls on a page in Chromium
    ./dev tests/perf/agent.py --only zoom,screenshot   only these calls

It opens a GTK 3 text window inside a 1280×800 nested session so screenshots have realistic content and actions cause
real redraws. With `RI3_AGENT_TIMINGS_FILE` (a path set by the script, unset in normal runs), `ri3` and `ri3-agent`
record each phase: request receive (`recv`), session connect (`conn`), action execution (`act`), settling (`settl`),
capture (`capt`), image encoding (`enc`), base64 (`b64`), IPC transfer (`ipc`) and MCP response send (`send`).

## What a frame of an app costs

    RI3_PERF=1 ./dev tests/perf/frame_cost.sh                       this build
    RI3_PERF=1 ./dev tests/perf/frame_cost.sh --before target/old   and an older one, for the difference
    RI3_PERF=1 ./dev tests/perf/frame_cost.sh --record              where ri3's instructions go
    RI3_PERF=1 ./dev tests/perf/frame_cost.sh --small --windows 5   a small change among 5 windows

The work ri3 does for each picture of an app, counted by the processor (instructions of ri3's main thread and of
ri3-session, user and kernel, per frame, and turns of the event loop per frame), not timed: the same build gives the
same numbers to a few tenths of a percent, so a change of 1 % shows in one run, where the efficiency suite's CPU times
move by twice their difference between runs (the host clocks its processors up and down). ri3 runs headless under
`ri3-session` (drawing with the GPU where there is a render node, else with pixman), a still window beside
`protocols_client video`, which plays 300 pictures at 30 a second as mpv does with `wlshm`: a moving gradient (every
pixel different, as in a video), a frame callback for each, the next one asked for at once in a message of its own,
and presentation feedback. Copying each picture into a texture is a third of ri3's instructions here; the rest is what
every app that draws costs, also scrolling and typing. `--record` samples ri3's main thread by instructions, with the
processor's last-branch records for call graphs where it has them (Rust keeps no frame pointers, and DWARF unwinding
stops in ri3's frames). Instruction sampling without precise events lands a little after loads that miss the caches,
so a function that reads cold memory (a client's buffer) looks dearer than it is: compare the counts.

`--small` plays `protocols_client small` instead: each picture changes a cell of 16x16 pixels of a buffer the app draws
into again (its frame callback in the same commit, no presentation feedback), as a key typed into a terminal, a
blinking cursor or a clock does, so that what ri3 does for every frame whatever it shows is not hidden behind the copy
of a whole picture. `--windows N` shows it among N windows (N-1 still ones beside it; 1: alone, filling the output),
where a cost that grows with the windows shows (borders, titles, the windows' frame callbacks); `--fps` and
`--frames` change the pace and the count.

What it does not see: the `udev` backend (the atomic commit, the plane assignment of smithay's DrmCompositor, the
vblank's turn of the event loop), llvmpipe's share and the VM's monitors, which the efficiency suite has. On a processor
with two kinds of cores it counts the larger ones and keeps ri3 on them.

## The efficiency suite

What everyday work costs ri3, next to i3 on Xorg, so that ri3 stays efficient everywhere and not only where something was
fixed once. In the virtual machine of `tests/vm`, on the real `udev` backend, with monitors that have planes and a vblank:

    tests/perf/suite.sh --quick --check     after a change to drawing, input or frame timing: ri3 only (about 3 minutes)
    tests/perf/suite.sh --check             every day on main: ri3 and i3, three rounds (about 25 minutes)
    tests/perf/suite.sh --update-baseline   this run becomes tests/perf/suite-baseline.json
    tests/perf/suite.sh --only pointer-across-1000,idle --desktops ri3,i3 --repeat 2
    tests/perf/suite.sh --only switch-focus --ri3-env RUST_LOG=ri3::frames=debug --ri3 target/old
    tests/perf/suite.sh --only video-window --profile video-window
    tests/perf/suite.sh --only idle --desktops ri3,i3 --trace idle
    tests/perf/suite.sh --help

It prints a table and what broke a limit, writes all numbers to `target/vm/suite.json` and its output to
`target/vm/suite.log`, and with `--check` exits with 1 if ri3 broke a limit that is not a known one. It waits for any
other benchmark on this machine to end first (`flock /tmp/claude-1000/ri3-perf.lock`, which `latency.py` users take too).
`--report target/vm/suite.json` judges a saved run again without measuring, e.g. after limits changed.
`--ri3 DIR` measures another build (a copy of `target/release` inside the worktree: the container sees nothing else),
`--ri3-env NAME=VALUE` starts ri3 with that in its environment (its log goes to `target/vm/suite-ri3-1.log`), and
`--profile WORKLOAD,…` samples where ri3's main thread (on i3: Xorg) spends its time during those workloads, into
`target/vm/profile-DESKTOP-WORKLOAD.txt`, and ri3-session's into `target/vm/profile-ri3-session-WORKLOAD.txt`: by
library, by function, and with what each function calls. The guest has no
PMU, so it samples by the clock, and DWARF call graphs often stop in Mesa and libc, which have no symbols there: trust
the flat view more than the inclusive one. Sampling costs time, so the numbers of a profiled run do not count.
`--trace WORKLOAD,…` records every system call and context switch of the window manager, its display server and the
bar (`perf trace` with `sched:sched_switch`; ri3, ri3-session, Xwayland and ri3-bar, or Xorg, i3 and i3bar) during
those workloads, after what each had open (to tell its fds apart) and the guest's Unix sockets with their peers, into
`target/vm/trace-DESKTOP-WORKLOAD.txt`: what woke each thread up (the call it slept in and what it did next) and why.
Tracing costs time too.

The daily run, for the agent that does it: in the main checkout on `main`, `tests/perf/suite.sh --check`. If it fails,
the `FAIL` lines say which workload and number; the baseline's `commit` is the last good one, `git log` from there and
`--only WORKLOAD --ri3 DIR` with an older build (a copy of `target/release`) find the change. Report it on the board. A
`known` line that no longer appears among the problems means something got better: say so, the baseline can be updated.

### The workloads

Each runs for a few seconds (`--seconds`, `--runs`) on a desktop set up the same way on both sides, as on the
developer's: icons in the titlebars (`title_window_icon on`, `padding 2px`), normal borders and focus that follows the
mouse (both the default), a bar with a clock, xfce4-terminal and Chromium (`--disable-gpu`: on both it draws with the
processor and sends ordinary buffers). Workspace 1 has a terminal, 2 a long page, 3 five windows side by side
(terminal, page, terminal, page, terminal), 4 nothing, 5 a floating terminal.

| workload | what happens | quick |
| --- | --- | --- |
| `idle` | five windows on the screen, nothing happens | yes |
| `pointer-terminal-1000`, `-125` | the mouse moves in circles within a terminal, a mouse of 1000 or 125 Hz | 1000 |
| `pointer-chromium-1000` | the same over the page in Chromium, across its text and links | |
| `pointer-desktop-1000` | the same over an empty workspace | yes |
| `pointer-across-1000`, `-125` | the mouse sweeps across the five windows of workspace 3: about 12 changes of focus a second | 1000 |
| `typing` | 10 characters a second into a terminal | yes |
| `cast-typing` | the same while the whole monitor is shared: on ri3 through the ScreenCast portal and PipeWire into shared memory (`examples/screencast_client`), on X by a program that reads the screen 30 times a second (`ffmpeg -f x11grab`) | |
| `terminal-flood` | a terminal shows `yes` as fast as it can | |
| `scroll-chromium` | the wheel scrolls the page, 20 notches a second, a second down and a second up | yes |
| `drag-floating`, `resize-floating` | Mod4 and the left or right button drag or resize the floating terminal, 1000 Hz | drag |
| `switch-workspaces` | Mod4+3 and Mod4+1 in turn, 10 times a second | yes |
| `switch-focus` | Mod4+k four times, Mod4+j four times, 10 a second | |
| `open-close` | Mod4+Return and Mod4+Shift+q in turn, 10 a second: opening and closing a terminal (`foot` on ri3, `xterm` on i3) 5 times a second | yes |
| `video-window`, `video-fullscreen` | mpv plays a video of 30 frames a second in half of the monitor (next to a terminal) and fullscreen; `wlshm` on ri3, `x11` (XShm) on X, both scaled by mpv on the processor | |
| `pointer-x11-1000` | the mouse moves in circles within an X11 terminal (`xterm`), 1000 Hz (through Xwayland on ri3) | yes |
| `typing-x11` | 10 characters a second into `xterm` (X11; only the character cell is damaged) | yes |
| `video-x11-window` | mpv plays the 30 fps video in an X11 window (`--vo=x11` on both sides, through Xwayland on ri3) | |
| `many-idle`, `many-switch` | 45 more terminals on workspaces 8, 9 and 10; nothing happens, then switching between those three | |
| `dual-idle`, `dual-pointer` | two monitors side by side; nothing happens, then the mouse sweeps across both and their windows | |

The mouse and the keyboard are uinput devices of `suite_probe.py` in the guest, written on a fixed schedule by a process
of their own. Both desktops move the pointer without acceleration (`accel_profile flat`, Xorg's libinput
`AccelProfile flat`), so it passes the same pixels on both. Monitors: the kernel's vkms, 1920x1080 at 60 Hz
(`--size`), each with a primary and a cursor plane. ri3 runs under `ri3-session` as from a console login and draws with
llvmpipe into the monitor's buffers; Xorg (modesetting, which refuses glamor on llvmpipe) draws with pixman. vkms puts no
picture together while nobody reads its checksums, so the monitors themselves cost nothing.

### What is counted

Per second of a workload (memory: MB), for each side: `wm` the display server and the window manager (ri3, ri3-session
and Xwayland if it runs; Xorg and i3), `bar` the bar (ri3-bar; i3bar), `clients` the programs on the screen, apart,
because their work is not the window manager's fault, and `system` the whole guest. The names are those of `cpu.py`.

- `wm.cpu_ms`: CPU time of all threads (`/proc/PID/task/*/schedstat`, the scheduler's nanoseconds; the time the host
  takes the processor away is not in it). ri3's is split into `wm.render_cpu_ms`, the threads of Mesa's software
  renderer, which does what a GPU does on real hardware, and `wm.own_cpu_ms`, the rest: what ri3 itself does, and what
  would still cost the processor with a GPU. Xorg draws with pixman in its main thread, so its number includes its drawing.
- `wm.wakeups`: context switches, voluntary or not (as `./health` and `cpu.py` count them); `wm.own_wakeups` the same
  without the threads of Mesa's software renderer (ri3's main thread waiting for them is counted, though it would not
  wait for a GPU: the kernel waits for that); `wm.faults`: page faults;
  `wm.anon_mb` and `wm.anon_growth_mb`: memory the side allocated itself (`Anonymous`), and how much that grew within
  the window (leaks).
- `wm.instructions`, `wm.cycles`, `wm.cache_misses`: `perf stat` in the guest, only if the host gives the guest a PMU.
  This machine's KVM does not (`/sys/module/kvm/parameters/enable_pmu` is `N`; `kvm.enable_pmu=1` on the kernel's
  command line changes that), so they are empty.
- What ri3 sent the monitors, from `ri3-msg -t frames` (counters in the udev backend since ri3 started): `frames`,
  `primary_redraws` (frames for which ri3 drew the picture on the primary plane anew, not only moved the cursor plane or
  showed a window's own buffer), `redrawn_mpx` (megapixels drawn there), `cursor_plane`, `scanouts`, `render_ms` (how
  long putting frames together took) and `pointer_motions` (events from the mouse). Asking for them between two windows
  wakes ri3 twice (the connection and its end), which is in neither window (what the processes did is counted from
  after the question, and the frames between two questions for the window's share of that time): until 2026-12-21 it
  was in the next one, 0.4 of ri3's wakeups a second where nothing happens, which i3 never had.
- `system.steal_ms`: time the host gave the guest's processors to others. With much of it, CPU times get noisy.

### Limits

`--check` judges ri3's medians three ways:

1. Against i3 and Xorg, when they ran in the same run (not with `--quick`): `wm.own_cpu_ms` at most 1.5 times i3's and
   Xorg's whole `wm.cpu_ms`, plus 5 ms a second. ri3's own work against all of theirs, their drawing included: generous
   to ri3, so what fails is clearly worse.
2. Against what the work needs, whatever i3 does: i3 is the floor, not the target. See "Budgets".
3. Against the baseline, the last good run of ri3: `wm.own_cpu_ms` and `wm.render_cpu_ms` may grow 1.6 times plus 5 or
   10 ms a second, what is counted much less: `frames` 1.15 times plus 3, `primary_redraws` 1.2 times plus 2,
   `redrawn_mpx` 1.25 times plus 1, `wm.own_wakeups` 1.3 times plus 30, memory growth by 4 MB, `wm.instructions` (with a
   PMU) 1.15 times. CPU times count only if they are also over the limit scaled by how much busier i3 was than in its
   baseline, when i3 ran too (as `baseline.py` does): a busy host slows both down, a change in ri3 only ri3.

Limits 1 and 2 that today's ri3 breaks are listed in the baseline's `known`, with the reason: `--check` reports them as
`known` and does not fail on them, but still on anything against the baseline, so they cannot get worse unnoticed.
Whoever fixes one takes its line out of `known` and writes a new baseline (`--update-baseline`, after a full run).

### Budgets

What a workload has to cost ri3's side (`wm.own_cpu_ms`, without the software renderer), built from what a unit of work
may cost (`EVENT_MS` and the others at the top of `suite.py`):

- A pointer event, read and handed to the window under the pointer: 0.05 ms. Xorg needs that much for the same events
  over a terminal (its input thread and main thread: 57 ms a second at 1000 Hz), ri3 over an empty workspace 0.048.
- A frame that only moves the cursor plane: 0.2 ms (an atomic commit with one plane's position; `render_ms` shows ri3
  puts one together in 0.04–0.08 ms).
- A frame with new contents of a window (its buffer taken in, damage, the commit): 1 ms.
- A change of focus, workspace or layout (titlebars, configures, focus events, the bar told): 2 ms.

So the mouse at 1000 Hz may cost 1000 × 0.05 + 60 × 0.2 = 62 ms a second (18 at 125 Hz), crossing windows 12 times a
second 24 more; typing, a key 3 ms; a video 1 ms a frame; dragging a window 2 ms a frame, resizing it 3. Besides CPU:

| what | budget |
| --- | --- |
| doing nothing (`idle`, `many-idle`, `dual-idle`) | 0.5 ms and 2 wakeups a second; 0.5 frames and 0.05 Mpx a second (the bar's clock changes every 5 s) |
| the mouse within one window or over nothing | no redraw of the primary plane but now and then the clock's (1 a second at most); a frame per refresh at most |
| the mouse over Chromium | 2 Mpx a second (what the page changes under the pointer, links) |
| typing | a frame per key (21 a second) with the line that changed: 1 Mpx a second |
| switching workspaces, focus | a frame per key (21 a second); the screen, or the two windows, once per key |
| a video | a frame per video frame (31.5 a second), its area once per frame; with a GPU and its own buffers fullscreen nothing at all (scanout, not possible here) |
| everything else | a frame per refresh and monitor |

i3 with Xorg breaks some of these too: see "Where i3 does more than it needs".

### Noise

The guest's CPU times depend on how busy the host is: its processors' clocks, other threads on the same cores (this
machine runs several agents' builds and benchmarks at once), caches. The same 4 s of `pointer-terminal-1000` took 42 to
156 ms a second of ri3's CPU time within one full run, the medians of two full runs were 90 and 128, those of quick runs
on the same code 41 to 66; i3's numbers move as much. Windows in which the host took the guest's processors away
(`system.steal_ms`) are among the slow ones, but not all slow ones have steal. What is counted barely moves: frames,
redraws and redrawn pixels within 5 %, wakeups within 10 % (not while idle: a handful a second). Hence:

- A window in which the host took more than 40 ms a second from the guest (`STEAL`) is measured again, up to as many
  more times as were asked for; the medians are of the quiet ones (`noisy` in the JSON counts the others).
- CPU times have wide limits against the baseline (twice), what is counted tight ones. Two deliberate regressions on
  2026-12-18: the pointer drawn into the picture instead of on its plane failed `--quick --check` in three workloads
  (`primary_redraws` 0.5 → 60 a second); 400 µs of extra work per pointer event failed it in four (ri3's own CPU time
  four to five times the baseline); 100 µs per event (1.2 to 1.6 times the baseline here) passed. A regression in CPU
  time alone must about double it to be seen, one that draws more, wakes up more or sends more frames is seen at once.
- The processor's counters would barely depend on the host: with `kvm.enable_pmu=1` on the host (`perf` is in the
  guest), the suite counts `wm.instructions` and checks them within 15 %, which would catch 100 µs per event.
- llvmpipe's CPU time per frame also depends on how busy ri3 keeps the processors, which the host clocks down between
  short bursts (intel_pstate, powersave): dragging a window, the same frames, damage and buffer ages took llvmpipe 240
  to 480 ms a second on 861d791 and 680 once ri3's own work fell from 300 to 85, and drawing in ri3's own thread
  (`--ri3-env LP_NUM_THREADS=0`) the whole of it stayed at 400 ms a second on both. The commit that only made the tree's
  look-ups cheaper (7c3f99f, nothing about what is drawn) already took it from 172–203 to 255–337 in paired runs. Compare
  `wm.render_cpu_ms` only where ri3's own work is about the same.
- Ten `--quick --check` runs of an unchanged ri3 (`main` at 6811481) against its baseline passed, with other agents'
  builds and benchmarks running meanwhile.
- Where nothing happens (`idle`, `many-idle`, `dual-idle`) each window is a whole number of the bar clock's changes
  long (5 s, also with `--quick`), and the warm-up takes the first change: with windows of 3 or 4 s, two changes in one
  window and none in the next broke the budget of 2 wakeups a second (about 7 of ri3 and ri3-session a change), and the
  first change after the setup, which also draws the setup's last picture into the monitor's other buffer (0.83 Mpx),
  broke that of 0.05 Mpx a second whenever it fell into a window (`main` at 4156eb1 and 0aefb15, 2026-12-21).

### Where ri3 stands

The baseline (2026-12-21, the branch idle-wakeups-reduce on `main` at 56aae4d, three rounds of two 4 s windows;
`switch-workspaces` from a run of its own, as Chromium on its workspace was busy in two of the three rounds of the whole
run, 24 frames a second instead of 20; ms of CPU time and wakeups a second; what ri3 sent the monitors; the clients' CPU
time on both sides). Against the one before (2026-12-21, 4156eb1): ri3 no longer wakes for the flip of a frame on a
quiet monitor that nobody waits for, and the suite no longer counts its own question for ri3's frames (many-idle out of
`known`; see below), and counts frames for each window's time (a monitor of 60 Hz showed 60.4 to 60.5 frames a second
before); the rest within the noise:

| workload | ri3 own CPU | ri3 render | ri3 wakeups | i3+Xorg CPU | i3+Xorg wakeups | frames | redraws | Mpx | clients ri3 \| i3 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| idle | 0.1 | 0.1 | 1.2 | 0.1 | 0.3 | 0.2 | 0.2 | 0.0 | 0.4 \| 0.5 |
| pointer-terminal-1000 | 56.8 | 0.6 | 2107 | 72.1 | 3007 | 59.9 | 0.2 | 0.0 | 83.2 \| 132 |
| pointer-terminal-125 | 15.1 | 0.6 | 369 | 18.3 | 376 | 59.9 | 0.2 | 0.0 | 16.5 \| 21.5 |
| pointer-chromium-1000 | 54.3 | 65.4 | 2150 | 83.8 | 2021 | 59.9 | 4.5 | 9.2 | 193 \| 267 |
| pointer-desktop-1000 | 29.5 | 0.5 | 1109 | 76.8 | 3009 | 60.0 | 0.2 | 0.0 | 3.8 \| 8.4 |
| pointer-across-1000 | 95.1 | 319 | 2140 | 166 | 2544 | 59.8 | 19.8 | 16.9 | 298 \| 334 |
| pointer-across-125 | 63.6 | 342 | 601 | 113 | 479 | 59.8 | 17.1 | 15.4 | 247 \| 233 |
| typing | 28.3 | 366 | 93.7 | 76.8 | 71.4 | 10.3 | 10.3 | 19.7 | 38.3 \| 16.6 |
| cast-typing | 49.1 | 548 | 116 | 129 | 162 | 10.4 | 10.4 | 19.9 | 47.4 \| 24.9 |
| terminal-flood | 46.5 | 667 | 838 | 141 | 515 | 58.2 | 58.2 | 111 | 1196 \| 1451 |
| scroll-chromium | 22.8 | 203 | 322 | 53.3 | 264 | 20.2 | 20.2 | 36.7 | 1051 \| 1006 |
| drag-floating | 79.8 | 680 | 1033 | 362 | 7010 | 59.9 | 59.9 | 25.7 | 1.0 \| 17.6 |
| resize-floating | 231 | 274 | 7072 | 427 | 6969 | 60.0 | 59.6 | 21.6 | 239 \| 157 |
| switch-workspaces | 28.0 | 304 | 172 | 159 | 341 | 20.0 | 20.0 | 41.0 | 35.5 \| 176 |
| switch-focus | 49.0 | 394 | 238 | 73.9 | 224 | 20.2 | 20.2 | 16.6 | 158 \| 136 |
| video-window | 58.8 | 516 | 308 | 27.5 | 60.6 | 30.2 | 30.2 | 29.9 | 233 \| 250 |
| video-fullscreen | 80.7 | 914 | 315 | 51.4 | 64.6 | 30.0 | 30.0 | 62.2 | 325 \| 572 |
| pointer-x11-1000 | 91.3 | 0.2 | 3131 | 66.8 | 3008 | 60.0 | 0.2 | 0.0 | 2.0 \| 1.9 |
| typing-x11 | 16.3 | 4.7 | 144 | 3.1 | 50.2 | 10.1 | 10.1 | 0.0 | 2.6 \| 2.9 |
| video-x11-window | 108 | 524 | 266 | 27.2 | 60.2 | 30.2 | 30.2 | 29.8 | 255 \| 266 |
| many-idle | 0.3 | 0.4 | 1.1 | 0.0 | 0.3 | 0.2 | 0.2 | 0.0 | 0.3 \| 0.4 |
| many-switch | 66.7 | 638 | 170 | 225 | 1008 | 20.2 | 20.2 | 41.4 | 58.0 \| 114 |
| dual-idle | 0.2 | 0.3 | 2.1 | 0.1 | 0.3 | 0.4 | 0.4 | 0.0 | 0.8 \| 1.0 |
| dual-pointer | 64.7 | 181 | 1673 | 130 | 2520 | 62.1 | 14.9 | 9.9 | 136 \| 235 |

Where ri3 does more than it should (the baseline's `known`):

- Moving the mouse: over a terminal ri3 and ri3-session need 62 to 64 ms a second at 1000 Hz (Xorg about 76, the
  budget is 62), over Chromium less than Xorg; every motion event costs ri3 a wakeup and ri3-session (forwarding it)
  another. What is left at each event are those wakeups and the system calls the work needs (`perf trace` in the
  guest): ri3 waits, libinput looks into its own epoll and reads the device twice, ri3 sends the motion; ri3-session
  waits, reads it and passes it on. Until 2026-12-21 (paired with main 4 times: 78 → 63 ms a second, ri3-session 30 →
  20, pointer-desktop 35 → 31) ri3-session waited with `ppoll` over all its sockets at each event, a third of its
  part, and ri3 made six system calls an event besides: calloop's polling set a timerfd and armed it and its notifier
  again, and ri3's watchdog set and stopped its timer at every turn. The 125 Hz mouse is within its limits since then
  (17.4 ms a second, Xorg 18.8). Since the second change of 2026-12-21 ri3-session no longer lists all its sockets anew
  at each event, only after one that may change them (paired with main twice: ri3-session 18.9 and 19.8 → 15.4 and
  14.1 ms a second).
- Crossing windows (12 changes of focus a second): 95 to 135 ms a second of ri3's own work, and 20 redraws a second of
  0.8 megapixels. ri3's own part of a change of focus, the borders and titles, is 30 kilopixels; the rest is
  xfce4-terminal and Chromium drawing their whole window again for their new focus (GTK 3 and Chromium damage all of
  it), as they would under i3, and the damage of the frame before, drawn again because the monitor flips between two
  buffers. Until commits that change nothing on the screen made no frame (smithay fork, see docs/smithay.md) there were
  31: Chromium redraws a corner of its shadow, which ri3 cuts off, a few ms after each change of focus.
- A key typed into the terminal redraws its whole window (2 megapixels).
- Switching workspaces or focus: 2 frames per key instead of one (3 with Chromium before commits that change nothing
  made no frame). The first has ri3's part at once (the new workspace, the borders); the second what the windows drew
  for their new focus and the bar its new button, 3 to 11 ms after the key. ri3 waits for that until the last moment a
  frame can start for the next vblank, but here that moment (2.5 ms and the slowest of the last eight frames before the
  vblank; llvmpipe takes 2 to 14 ms a frame, also on a smaller monitor) has mostly passed when the key comes. Drawing the
  first frame later would show the change a refresh later. And because the monitor flips between two buffers, the
  second frame draws the first one's damage again: two screens per workspace switch, 1.6 megapixels per change of focus.
- A video: 1.3 to 2.8 ms of ri3's own work per frame, three times Xorg's; only the video's area is drawn, once per
  frame, and a buffer in shared memory cannot be scanned out. Of ri3's main thread in `video-window` (51 ms a second,
  profiled with frame pointers on 2026-12-21), 42 % is the one copy of each frame into a texture, which Xorg does too
  (into the screen); llvmpipe's own share of that thread (setting up the draw, its fence, which ri3 waits for because
  vkms cannot) about 12 %; the atomic commit 5 %, most of it vkms mapping the framebuffer, which real hardware does not;
  the event loop's system calls and sending to the clients about 8 %; ri3's and smithay's own code (damage tracking, the
  list of what is drawn, presentation feedback, frame callbacks, the commit) about a quarter. ri3-session takes 3 to 4 ms
  a second: mpv's commit and its request for the next frame callback (a message and a turn of ri3's own: mpv asks as
  soon as it has the last one) go to ri3, the buffer's release, the frame callback and the presentation feedback come
  back in one message, and it passes them on as they are. Until 2026-12-21 ri3 did a fifth more instructions per frame
  (`frame_cost.sh`: 330 000 → 252 000): smithay hashed element ids with SipHash and asked every user data and cached
  state for its type, the background color of each picture was found by comparing its 81 samples with each other,
  `space.refresh()` ran after every request and vblank, and every frame looked through all surfaces for fifo barriers
  (pairs in the VM: 61.5 → 59.7 ms a second, its main thread 53.4 → 51.3). Then another eighth (252 000 → 222 000,
  ri3-session 32 000 → 9 000 user and 48 000 → 36 000 kernel instructions, a wakeup less a frame): the buffer's release
  went to the client in a message of its own before the frame callback, every picture had its background color sampled
  and made ri3 look for its outputs again, the damage tracker built its list of elements anew, and ri3-session took
  every message apart and listed all its sockets at each turn (pairs in the VM, twice: `video-window` wakeups 309 →
  278 a second, ri3-session 7.6 → 3.0–4.2 ms a second; `video-fullscreen` 316 → 287, 6.5–7.1 → 3.2–4.0).
- X11 apps through Xwayland (`pointer-x11-1000`, `typing-x11`, `video-x11-window`): every input event and frame crosses
  three WM-side processes (`ri3`, `ri3-session` and `Xwayland`) instead of `Xorg` and `i3`. In `pointer-x11-1000` each
  1000 Hz motion wakes all three (3000/s + 60 cursor plane frames, ~91 vs ~67 ms/s on Xorg+i3). In `typing-x11` xterm
  only damages the character cell (0.0 Mpx/s), so the remaining ~16 ms/s (vs Xorg's 3.1) is the per-frame DRM atomic
  commit (vkms vmap), Mesa/llvmpipe setup and watchdog timer re-arm at 10 Hz. In `video-x11-window` without glamor,
  Xwayland spends 88 % of its ~50 ms/s in `pixman_blt` copying XShm into `wl_shm` before ri3 (~54 ms/s) uploads it into
  a texture (two CPU copies per frame vs Xorg's one straight to the framebuffer). On 2026-12-21 (paired 3 rounds ABBA+AB),
  resolving `X11Surface` lazily in `DndFocus` instead of per pointer motion (`pointer-x11-1000` 94.1 → 90.1 ms/s),
  compact `Debug` on `KeyboardFocusTarget` so smithay's `send_keymap` span no longer dumps `X11Surface` on every key
  (`typing-x11` 18.2 → 17.1 ms/s), and deferring `wl_buffer.release` to `render::push_window` for visible X11 windows
  with a pending frame callback (coalescing release with `wl_callback.done` in one `sendto`: `typing-x11` 165 → 147
  wakeups/s, `video-x11-window` 337 → 282 wakeups/s and 111.7 → 108.1 ms/s).

Where nothing happens (`idle`, `many-idle`), ri3 and ri3-session wake 0.8 to 1.6 times a second, with two monitors
(`dual-idle`, still in `known`) 1.4 to 2.8, where Xorg wakes 0.2 to 0.4 and i3 not at all (`--trace idle` shows each
wakeup). At each change of the bar's clock (every 5 s):

- ri3's main thread wakes for the bar's commit; for the moment it draws before the vblank, where there is still time
  to wait for it (with a GPU nearly always, in the VM mostly not: llvmpipe's frames take long, so that moment has
  passed); and here once to four times more for each monitor's frame, waiting for llvmpipe's threads (each that
  finishes after the main thread began to wait wakes it, and so may the lock they share), which makes most of the
  difference between the runs. A GPU's work the kernel waits for.
- ri3-session wakes twice, to pass the commit on and the buffer's release: the message of 8 bytes the bar gets after
  each of its pictures is `wl_buffer.release`, as ri3 gives a buffer back once it copied it, and the bar draws its
  next picture into it. Both are needed while the bar's messages go through ri3-session (so that it outlives a
  restart of ri3).
- Xorg wakes once, for i3bar's drawing.

Until 2026-12-21 ri3 also woke for the flip of that frame, which said only that the monitor could take the next one:
it now reads that when it wakes up for something else (`unwatched_flips` in `ri3-msg -t frames`, see
docs/development.md), 6 pairs with main: idle 1.27 → 1.02 wakeups a second, many-idle 1.25 → 1.12, dual-idle
1.80 → 1.38. And the suite counted the probe's question for ri3's frames between two windows, twice a window (0.4 a
second). Drawing at once on a quiet monitor would save the wakeup before the vblank, but a key that comes between that
frame and the vblank would then wait a refresh more.

### Where i3 does more than it needs

What ri3 already does better, and should keep:

- Every pointer event wakes Xorg twice (its input thread, then its main thread): 3000 wakeups a second at 1000 Hz
  against ri3's 1100 over an empty workspace; i3 itself also wakes for the pointer over its root window.
- Sharing the screen on X means reading all of it 30 times a second whether it changed or not: Xorg's work grows by
  40 to 70 % while typing; ri3 sends a frame only when something changed.
- On X, a window that is uncovered or shown again draws itself anew: switching workspaces costs i3, Xorg and the
  clients more than ri3, which keeps their pictures, dragging a window costs Xorg more than ri3, and fifty windows make
  workspace switches dearer on X (`many-switch`).
- A terminal flooding its window: Xorg draws the text, 40 to 50 % more CPU time than ri3's own work.

### What it does not see

- A GPU: llvmpipe composites what a GPU would, and Chromium and mpv draw with the processor. `wm.own_cpu_ms` is the
  part that a GPU would not take over, but how long a GPU takes and what uploading buffers to it costs is not measured.
  Nor is the GPU's own scanout of a window's buffer: the windows here send shared memory, which no monitor can show
  directly, so `scanouts` stays 0 and a fullscreen video is composited.
- Instructions and cache misses, without a PMU in the guest (see above).
- The developer's 4K monitor: pixels cost in proportion (`--size 3840x2160` works, and takes longer).
- Input latency and when frames reach the monitor: `latency.py` and `monitor.sh` measure those.
- On the running desktop, `./health` looks at idle and, if the mouse happens to move while it looks, at what that costs
  ri3 and ri3-session (from `ri3-msg -t frames`' `pointer_motions`, nothing injected).

## Restart

How long `ri3-msg restart` (each `./update`) holds the desktop, in the virtual machine of `tests/vm` on the `udev`
backend under `ri3-session`, with release builds:

    tests/perf/restart.sh                                     target/release, both scenarios, 5 restarts each
    tests/perf/restart.sh --before target/old --repeat 3      an earlier build (a copy of target/release) against it
    tests/perf/restart.sh --build a=DIR --build b=DIR         any builds, also a new ri3 with an old ri3-session
    tests/perf/restart.sh --check                             fail on a monitor that lost its picture, a handover that
                                                              ran out of time or a median freeze above its limit

`simple` has two foot windows and a bar, `realistic` icons in the titlebars, xfce4-terminal, xterm (X11), Chromium,
windows on another workspace and 15 input devices like a sound card's jacks, which libinput opens and leaves alone, as
the developer's desktop has. Each build runs `--rounds` restarts in a session of its
own, `--repeat` sessions in turns with the other builds. The numbers come from ri3's log and the guest's clock:

- `freeze`: from the moment the old ri3 left (`making room for the next ri3`) to the new one's first picture (`the
  desktop is back on the monitors`). Nothing moves and nothing answers meanwhile; the picture is the old one.
- `total`: from `ri3-msg restart` to that first picture. Most of the time before the freeze the new ri3 gets ready while
  the old one still runs.
- `key`: a key pressed 2 ms after the old ri3 left, until the focused foot has it, from that moment. It has to arrive,
  after the first picture.
- `tree`: until `get_tree` has every window back in its place.
- `to_running`, `to_gpu`, `to_handover`, `handover`: the freeze in steps, from the leave to `ri3 is running`, to `GPU
  added`, to the handover's start, and the handover itself (the apps' windows coming back with their contents).
- `overdue`: handovers that ran out of their second; `dark`: what the kernel's function tracer saw of the monitors going
  dark or getting a mode (as in the VM scenario `restart`).

It waits for any other benchmark on this machine (`flock`), as `suite.sh` does, and writes its output to
`target/vm/restart.log`. What it does not see: a real GPU, whose driver takes longer to load than virtio's, and how long
the kernel takes for an RCU grace period on a desktop with many processors and processes. Closing an input device that
libinput left alone waits for two of them: 4 to 7 ms each in the VM, 30 to 70 on the developer's desktop, where the 15
jacks held up the input for 0.8 to 1.5 s after every restart until ri3 closed them after handing the devices over
(2026-12-22). ri3's log says what held up a turn of its event loop (`a turn of the event loop took long`) and the input
devices (`the input devices are open`, see docs/development.md): read it after a restart on real hardware.
