# Board

Everything that was reported or planned and is not finished, so nothing gets lost between sessions. Agents: read this
first, and change it in the same commit as the work. Keep it short; details belong in docs/ or the commit. The repository
is public: nothing private in here. Newest reports go to the top of their column.

States: **now** somebody works on it · **next** in this order · **waiting** for the developer · **later** known, not
urgent. Finished things move to the end and are deleted after a while.

## Now

Goal for speed: no action slower than on i3 without a compositor, every operation, first change and finished picture.
i3 is the floor, not the target: each action costs what it has to, better than i3 where i3 does more than needed.

| what | where | notes |
| --- | --- | --- |
| At every start smithay's X11 window manager takes `_XSETTINGS_S0` from xsettingsd when xsettingsd had it first, and xsettingsd exits ("took a selection from us"): every other restart, GTK apps on X11 lose its settings | now (Opus) | found 2026-12-22 while following a restart |
| A new input device (VM scenario `tablet`) holds the event loop for 124–233 ms inside smithay's libinput handling (`a turn of the event loop took long`): the whole desktop stands still when a mouse, keyboard or headset is plugged in | now (Neon) | |
| A resize costs ri3 10.3 M instructions with the CPU renderer, 8 M with the GPU (budget 4): pixman copying and drawing the shm buffers about half, page faults of the apps' new shm pools and their unmapping, the keeper's kernel time (a quarter with the GPU), the whole state written as JSON after every command | now (two Opus review Neon's) | Neon: 10.4 → 5.4 M with the processor, 8.7 → 5.9 M with the GPU (shm pools read with pread instead of mapped, a 32 MiB PBO ring, the keeper lets go of ended pools, a shorter saved state) |

tests/visual records every frame ri3 draws and finds flashes, flicker, half-drawn and stretched frames: nothing about
speed is merged before its recording was looked at. Rule for all of them: what only makes the headless benchmark quicker does not count. The measure is
a real monitor, against i3 on Xorg without a compositor (the developer had no picom): it draws into the buffer on the
monitor at once, never waits for vblank and tears, so a tear-free ri3 loses about half a refresh on average (8 ms at 60 Hz).

Each branch has its own worktree and subagent thread. When one is done: review, rebase onto `main`, all checks, `./update`,
tell the developer what to try, remove the worktree.

## Next

1. Still slower than i3 (tests/perf/latency.py headless, medians, 2026-12-21): a layout that resizes windows shows
   first after 6–12 ms (i3 0.4–1.5), because ri3 waits until the windows drew their new size; `immediate_resize enabled`
   shows it after 0.4–1.5 ms, old contents in place and the window's own background beside them as on X11, but on a
   monitor with vblank (the VM: vkms 60 Hz, no tearing) its finished picture came 5 ms later on average (the picture in
   between takes a refresh and the processor), so it is not the default: it needs the real GPU with tearing to decide.
   The finished picture of resizes is 7–12 ms (i3 4–8): the Wayland apps draw their new size in that time (foot 5–6 ms,
   GTK 6–11 ms; xterm under i3 redraws in the X server in about 3), ri3's own part is 1–2 ms (in Now). xterm through
   Xwayland: as quick as i3 with the GPU (4.1 ms), 9 ms with the processor, where Xwayland resizes and copies it
   itself in 3–5 ms. Quicker than i3 by now: finished picture of tab and workspace switches, xfce4-terminal. GTK on X11
   draws a new focus in 4–15 ms, which is GTK and XRender, not ri3 (measured). XDamage instead of the fixed hold of at
   most 5 ms was measured: no gain.
2. Color management and HDR. Needs the developer's eyes: no test shows how it looks on a real HDR monitor.

## Waiting for the developer

- Nothing to decide. Just use ri3 and say when something is slower than on i3, flickers or breaks; only the real
  hardware shows: waking up from sleep, a second monitor, sharing a window in a call, tearing after a key.

## Later

- To try on the real GPU: the render-node renderer for the monitors and GBM in a thread after a restart (another
  ~18 ms in the VM, but a GPU path only restarts would take).
- ri3-session gives up on Xwayland when a ready ri3 has not taken it back within a second of the old one's end (a slow
  start after a crash).
- `configure_hidden_now`, run for a deferred `hidden_pending` while a transaction is in flight, may tell a window that
  this layout is about to show its old hidden state (no focus, the old size); likelier under load. Older than
  2026-12-22's fix of what windows nobody sees are told; found by reading.
- A consumer that pauses a screen cast and resumes it without a new size (OBS hides and shows a source) can get every
  frame one cycle late: a frame queued just as it paused waits in the stream's io, and ri3 clears that only when new
  buffers come (`forget_unsent_frame`). Not reproduced; from PipeWire 1.6's code (2026-12-22).
- When xterm (X11) is resized, one frame sometimes shows its whole tile filled with the background, without contents;
  also on `main` (tests/visual, `x11` "resize", 2026-12-21). Not the 5 ms hold: it shows with the full hold too, and
  a shorter one shows it more often (Opus, 2026-12-22).
- Opening xfce4-terminal costs ri3 39 M instructions instead of 32 since a new window counts as an action (2026-12-21):
  more pictures, finished 15 ms sooner (57 ms, i3 61 ms and 71 M). Still less than i3; worth a look with the open work.
- A window ri3 once took for slow (its answer later than the layout's 30 ms) gets its turns only in step with the monitor
  after that, so its next answer, ready in 20 ms, comes up to a refresh later and looks late again: the state sticks
  (seen in e2e `waited-frames` under load, which now waits as long as it takes). And after a stall of the client or of
  ri3 the estimate of a window's answer time turns careful on purpose: too few late samples, or an answer within two
  pictures, clears its history, so for a few layouts it draws at once (`waited-frames` "paced" on the GPU, 1 run in 5).
  Both are frame pacing heuristics to decide with the perf suite.
- e2e `restart-apps` "xterm takes the keyboard" failed once under heavy load (33): likely Xwayland's own race, its
  `SetInputFocus` comes over the X connection and the keys over `wl_keyboard`, and a busy Xwayland may handle the keys
  first. On X11 the server keeps the order.
- The agent's `RETURN_STILL` (400 ms): a field that took part of the text and is still for 0.4 s gives
  `text_unconfirmed` although the picture already shows it all (`agent-mcp5` "alpha beta gamma delta … settled",
  `agent-mcp4` "1000 characters" under load). A trade between refusing quickly and waiting 2 s.
- Scenarios with fixed speed limits fail under heavy load by their nature (loads of 18 and more): `agent-mcp5` "ten
  steps … under a second", `agent-mcp6` "at once", `pacing` "120 frames in 1900–3500 ms", `a11y` (a screenshot stays
  covered until an AT-SPI look with its 40 ms budget confirms the page is gone) and `focus`.
- Idle still costs about 1 wakeup a second where i3 has 0.2, all from the bar's clock: per change ri3 once for the
  bar's commit and, where there is time, once more just before the vblank (drawing at once on a quiet monitor would
  save it, but a key pressed between that frame and the vblank would wait a refresh longer), ri3-session twice (the
  commit and `wl_buffer.release` go through its proxy, by which the bar survives a restart of ri3); Xorg once.
  `dual-idle` stays in `known` for llvmpipe's waits, which only the VM has.
- A key that switches the workspace or the focus still gives 2 frames in the VM: ri3's own part at once, the windows'
  answer 3–11 ms later; waiting for them would cost a refresh there, as llvmpipe takes 2–14 ms a frame. Whether a real GPU
  makes it one: `ri3-msg -t frames` on the developer's monitor. A playing video costs ri3 3 times Xorg's CPU a frame
  (60 against 18.9 ms/s): the copy into a texture is 42 % of ri3's main thread, llvmpipe and vkms a sixth, ri3's and
  smithay's code a quarter; shm buffers cannot be scanned out. Importing them without a copy (udmabuf) would mean
  holding the client's buffer until the next one, which ri3 now gives back at once (GTK and foot would take new pools). A pointer
  crossing windows redraws what the clients redraw on a change of focus (whole windows, as under i3).
- Moving the mouse over a terminal costs ri3 and ri3-session 62–64 ms a second (Xorg 76, the suite's budget 62): what
  is left is one wakeup of each per event and the system calls it needs.
- A new window that takes longer than 30 ms with its first picture (gtk3-demo in 3–4 % of opens) is shown for a frame
  with an empty tile: since 2026-12-20 in the background color of that app's last picture (white for gtk3-demo), but an
  app's first window gets `client.background`, black by default as in i3.
- Seen once in a full run: `agent-mcp4` (a picture taken as settled while a busy page showed 0 of 10 keys: the 5 ms a
  key for its renderer lost under load). Passes alone.
- e2e `agent-mcp5` failed once with runs side by side with `ambiguous_window` in `conditions`; not seen in four full
  runs since each scenario has its own Chromium profile.
- Once in about fifteen logouts in the VM the login screen stayed black, with X running. Not explained. The scenario
  `display_manager` watches for it.
- `Failed to render texture …, import for wrong devices` in the log now and then: a window's contents were not drawn for a
  frame. Found by `./health` on 2026-12-17.
- e2e `x11-sync` failed once in a full run (2026-12-21): `ri3-msg -t timings` had no change for the resize 1.2 s after
  it; passes alone.
- `vt_switch` failed once at its first step (Mod+Return opened no terminal), not seen again in 40 runs.
- The udev backend waits for the GPU itself where the kernel cannot (`element.sync.wait()` in `backend/udev.rs`); seat
  access through libseat is synchronous, in ri3-session and in the udev backend.
- After a restart three windows (Chromium, Thunderbird, xfce4-terminal) were taken for new ones and lost their places,
  once, on the real desktop, under the ri3-session from before the login fixes; not seen in the VM with the same programs.
  Places now wait 5 s for late windows, and the log says which window came back, which is late and which was not recognized.
  A likely cause was found and fixed 2026-12-20: a window an app hid (Thunderbird keeps hidden ones) put the app's
  windows after it one place off, so they came back as new ones. Watch whether it happens again.
- A restart sometimes holds the old picture for a whole second instead of 50 ms (`the desktop is back on the monitors
  after=1.02s`): something did not have its contents in time.
  Maybe the same cause as the bar that died (2026-12-20): ri3 said Ready before its input devices were open, so windows
  often came back without a size within `ri3-session`'s second. Watch the log for `the input devices are open after=`.
- `second_gpu` failed once in the VM: the new GPU could not be read yet when it was announced.
- `restart` in the VM failed once at "and can be unlocked" (after a crash while locked), and `restart_input` let go of
  Shift one letter early, both with four test runs side by side on 2026-12-18; both pass alone.
- A frame drawn when a layout stopped waiting for a slow window is not counted in the reserve before vblank: if that
  takes longer than the reserve, such changes of focus come a refresh late every time. Look at `extra` in
  `RUST_LOG=ri3::frames=debug` on the real monitor.
- X11 apps are blurry on scaled monitors. Tooltips of tray icons.
- Nothing is sent to smithay (no issue, PR or comment) until the developer says so, and only after the README and docs
  were cleaned up. Then: the fixes of the fork (docs/smithay.md), and asking for ri3 in smithay's list of
  compositors as "i3-compatible tiling Wayland compositor with built-in computer use for AI agents".
- `a second screen locker was refused: the session is already locked` in the log: swayidle starts swaylock again while
  the screen is locked (its timeout or before-sleep); ri3 refuses the second one and the first stays. Harmless.
- In the VM's `restart` scenario "crash: the picture is the same" failed once with tests running side by side;
  passes alone.
- Seen in recordings, the apps' own: GTK 3 looks unfocused for one frame after a workspace switch (the focus wait of
  the speed fixes should cover it); Chromium's scroll bar vanishes for a frame when it is resized, and a new Chromium
  window is white in its first frame.
- A new Chromium surface (the "press Esc" notice) asks for its fractional scale before it is a subsurface of its window,
  and gets the first monitor's (1.0 instead of 1.5) until the next layout, about 220 ms later: blurry for that time.
  Only with a scaled monitor; needs a test client with fractional scale.
- Chromium cuts emoji typed by key to 16 bits; text-input (see above) may be the way around it.
- Custom modes, adaptive sync, the pointer in screenshots, dmabuf screencopy.

## Decided

- 2026-12-21 Decided by the lead: a forged `XdndFinished` after a drop onto an X11 window stays possible. X11 does not
  say who sent a client message, so any X11 app can end such a drop early (with a "move", the Wayland source may then
  delete what was dragged before the copy is done); any X11 app can already read the others' keys and windows, which is
  worse. Xwayland's own memory is Xwayland's (not fuzzed by ri3). The security scan and the bug hunts are in Done.
- 2026-12-20 Decided by the lead, as the developer asked not to be asked: no more MCP rounds with GPT Astra (her findings
  were real, but each round added less and the tool descriptions cost every agent ~10k tokens); the MCP gets fixes from
  real use. Not done: a line about ri3 in the developer's private agent instructions, `kvm.enable_pmu=1` on the host
  (the nightly suite catches regressions that about double the cost without it), pasystray rebuilt with its icon (the
  volume keys work without it). `immediate_resize` stays off until it can be measured on the real monitor.
- 2026-12-18 A secret typed by an agent (`type` with `from_command`) is guarded against the web page and against coming
  back to the model by accident (screenshots, titles, error messages), not against native programs in the agent
  session: they run as the user, like everything on ri3's IPC socket. Guarding must not make anything wait: what is not
  known to be safe yet is masked in the picture, not waited for.
- 2026-12-18 Portals guard against sandboxed apps (Flatpak, snap) and ask the user; they are no barrier against the
  user's own unsandboxed programs, which can already do anything through ri3's IPC socket (`exec`, as on i3). Grants
  remembered in files of the user are therefore fine.
- 2026-12-18 Agent sessions are not a security boundary: agents have the user's command line and files anyway, and no
  agent is assumed malicious. What keeps them in their session guards against accidents only; no sandbox for them.
- 2026-12-18 Subagents: whichever model fits the task, freely. So far Gemini 4 Neon finds the most (its changes need a
  careful review for shortcuts), Opus for merging, reviews and what must work the first time, GPT Astra for precise
  measurements and diagnosis, GPT-6 Sol with Daybreak access for full security scans.
- 2026-12-18 `fullscreen` (mod+f) as on i3: a Wayland window gets the whole monitor but is not told it is fullscreen,
  so Chromium keeps its tabs; an app's own fullscreen (F11, a video) is the real one.
- 2026-12-18 Speed against i3 without a compositor (the developer's i3): single changes (a key, a command, a click after
  a quiet moment) go to the monitor without waiting for vblank, tearing once like on i3; anything that keeps changing
  (video, scrolling, animations, dragging) stays in step with the monitor. Default on, can be switched off. Whether the
  new layout shows before the windows have redrawn is decided on recordings of both.
- The dictation tool (ttser) is ported by its own agent; ri3 offers it the GlobalShortcuts portal and input-method-v2.
- Agent sessions keep access to the user's files and to password managers that ask on the user's desktop. No private home.
- Checked fixes go live at once by `./update`.

## Done lately

- 2026-12-22 A title cut off with `…` keeps its picture while its bar's width changes and pango keeps the same glyphs
  (a container of tabs that is resized): five tabs with long titles narrowed by 240 px and back, headless-gpu,
  instructions of ri3 322 → 271 M and 283 → 220 M in 4 px steps, 1055 → 982 M in 1 px steps; ri3's memory after five
  such drags +3.8 → +0.3 MB. Every picture kept is checked byte for byte against one drawn anew at that width (Arabic,
  Japanese, emoji, ligatures, italics, scales 1–2). A short right-to-left title starts 2 px further left than before.
  From Neon's work, reviewed by Opus, who left out one Pango layout shared by all calls (1 %). `fast/resize` is
  unchanged (10.4 M): short titles were already kept since 8cdfe3f.
- 2026-12-22 A resized X11 window without `_NET_WM_SYNC_REQUEST` (xterm) that Xwayland draws on the GPU is held
  back until 3 ms after Xwayland's `ConfigureNotify` of its new size instead of 5 ms from the request (glamor resizes
  it in 0.2–0.5 ms): headless-gpu, xterm resize, split, to tabs 5.5 → 4.1 ms, close 6.2 → 4.6 (i3 3.9–4.3); drawn in
  time in 152 of 152 resizes. Where Xwayland draws with the processor and on monitors in step with vblank it is held
  as before. From Neon's work, reviewed by Opus, who left out the rest: 1.5 ms and a time learnt per window let 10 of
  154 resizes show xterm half-drawn and more frames with only its background (6–8 of 60 operations, main 1–5); the
  GPU times of `latency.py` count such a commit as drawn (now said in tests/perf/README.md).
- 2026-12-22 A change of focus, tab or workspace whose next vblank no frame can reach any more waits for the windows
  until the refresh after it, instead of drawing at once and showing their answer a refresh later (`Pace::answer_deadline`,
  from Neon's work, reviewed by Opus). monitor.sh, VM 60 Hz, two runs of 90 changes each: finished picture foot
  25.8 → 24.3 and 26.6 → 23.1 ms (p95 43 → 31–33), xfce4-terminal 32.3 → 27.5 and 32.4 → 29.3 ms; first change and
  other operations as before. Left out: the 75th percentile of the last frames instead of the slowest; it paced every
  frame and stopped slow frames from raising the estimate, so paced frames came a refresh late 3 times as often
  (1.4 % → 4.0 % across seven suite workloads, the pointer crossing windows 5 → 24 of ~330) and the first change of
  resizes came 1.6 ms later. The slowest frame in the estimate was not the main loss: the frame after the wait is
  often the slow one.
- 2026-12-22 After a restart the keyboard and mouse no longer stand still for a second on the developer's desktop
  (0.8–1.5 s at every restart since 2026-12-19; before the input thread the whole desktop stood still, and Xwayland and
  its X11 apps were ended at every other restart, as ri3-session gives up on a client a ready ri3 has not taken back
  within a second). ri3 reads what was typed during a restart through descriptors of its own before libinput has the
  devices; for the 15 of the 26 that libinput leaves alone (a sound card's jacks, HDMI audio) these were the last ones
  open, and closing each waited for two RCU grace periods (30–70 ms there) before the devices went to the event loop.
  Now the input thread hands them over first and closes them afterwards, once ri3-session closed its own. Found by
  reading the new ri3's threads from /proc during two real restarts (main thread idle, `ri3-input` in `__wait_rcu_gp`
  for 1.0 and 1.3 s); not Xwayland, the keymap (xkbcomp of `pl`: 5 ms) or ri3-session's wait for sizes.
  tests/perf/restart.sh realistic now has 15 such devices: key 222 → 61 ms (under the ri3-session of the developer's
  login 215 → 73 ms), freeze unchanged (60 ms). ri3's log now says what held up a turn of its event loop over 100 ms
  (`a turn of the event loop took long`), a wait for Xwayland that long (`waited long for Xwayland`; ri3-session too
  from the next login) and how long the input thread took; the look for stray bars goes through /proc in a thread.
  By Opus.
- 2026-12-22 Windows nobody sees are compared with what they were told last, not with the layout shown before (fix of
  ee3603a; debug builds stopped on its check in `agent-mcp` under load). A layout that `finish_layout` lays out anew
  while showing it (a floating window that drew another size, a window that left) is never shown on its own, and a
  window on another workspace it gave the focus or a size kept that (release: it went on thinking it had the focus;
  keys never went to it). The same for a window that came back after a restart while a layout was in flight (no size
  at all) and for a queued layout told at once (`immediate_resize`). A hidden window taking itself off the screen while
  its commit waits (GPU, commit-timing, fifo) is told nothing, as before; the debug check no longer stops there. A
  change of focus by the pointer with 45 windows elsewhere costs what it did (321.0 k → 321.4 k instructions; 383.4 k
  without skipping). New e2e `hidden-windows` (fails on main). By Opus.
- 2026-12-22 A layout that resizes several windows no longer waits after the last one drew while ri3 uploads all their
  shm buffers: where the GPU draws, each window but the last has its new size uploaded as ri3 holds its commit back and
  gets the buffer back at once (smithay `release_pending_shm_buffer` now takes surfaces that show a buffer of another
  size; it goes into a new texture). headless-gpu, medians: the layout's frame 0.3–1.6 ms after the last window drew
  instead of 1.0–2.6, the finished picture mostly 0.5–1.7 ms sooner, ri3's work the same. Not where the processor draws:
  pixman would take new memory for it (up to 950 more page faults, 1 ms more of ri3 for open and close) with no picture
  sooner. e2e `transactions` checks with a client that destroys each buffer as it goes back that the old picture stays
  until the layout and the new one shows with it. From Gemini 4 Neon's branch, reviewed by Opus; left out: its
  `MultiTextureInternal` check (dead code) and a racy release count in the test.
- 2026-12-22 `floating enable` of a window that rounds its size (foot, xfce4-terminal, Chromium) is one change of the
  layout instead of two: the size the window drew is taken into the layout before it is shown, and the window is not
  told it again (it counts as told, so a later `resize set` back to the size asked before still tells it). ri3's own
  work per float 0.2–0.9 ms and 2–5 wakeups less; times as before (`latency.py --details`, 10 rounds: the 2–3.6 ms
  first thought were not there, the second layout was shown in the same turn). gtk3-demo draws the size it is given:
  unchanged (its 12 ms against i3's 8 are GTK restyling a window that stops being tiled). From Neon's branch, reviewed
  and rewritten by Opus: Neon's kept size left a container larger than its window after `resize set` to that size,
  and made a debug ri3 panic for a hidden floating window.
- 2026-12-22 A screen cast that gets a new size no longer sends, now and then, a first buffer ri3 never filled (all its
  data blocks empty and not marked corrupted). PipeWire 1.6 keeps a frame queued just as the consumer paused the stream
  for the new format in the stream's io and attaches that io unchanged to the new buffers, so the frame's number named a
  new, unfilled buffer, and every frame after it went out one cycle late: a window that stopped changing stayed in the
  stream as it was before. Chromium imports such a GPU buffer, fails, drops that memory layout and renegotiates; OBS skips
  it but kept the late frames. ri3 clears such a frame when the new buffers come. Seen twice in full GPU runs under load
  (the test client's `EGLImageCreationFailed` at 1276x696, then "empty buffer not marked corrupted");
  `RI3_CAST_FRAME_ON_PAUSE=1` forces it at every new size, and run-all.sh runs `screencast` so. The scenario no longer
  passes when its client dies (a write to the dead client ended it with SIGPIPE and run-all.sh said all passed); the
  client skips buffers marked corrupted, as Chromium and OBS do, and reports any frame it cannot read. Found on the way:
  a frame drawn just before a new size went into a new buffer at the same address with the old stride (PipeWire ≥ 1.4.8
  refuses that); buffers have serials now and such frames are dropped, and a buffer without memory goes out marked
  corrupted. The 422x696 in the log is the group's real size while the scenario's new window stands beside it. By Opus.
- 2026-12-22 A small change of the picture (a key typed, a clock, a cursor) no longer costs ri3 the same work for every
  window on the monitor: per frame (`frame_cost.sh --small`, headless-gpu) alone 135 k → 120 k instructions, among 5
  windows 242 k → 170 k, among 10 396 k → 229 k, a video frame 217 k → 196 k. smithay's damage tracker takes the frame
  before's occlusion and states when only pictures changed (tested against the full pass over 3000 random frames), and
  a surface's texture is not imported again; borders and titles are kept while their layout, look and icons stay
  (`tests/e2e/decorations.sh`); frames look for presentation feedback only while a surface asks; a picture of which
  less than a tenth changed since its background sample is not sampled again. From Gemini 4 Neon's branch, reviewed and
  partly rewritten by Opus. Not taken: caches of frame callbacks and of shm buffers to release (a miss stops an app or
  keeps its buffer), the watchdog's longer quick sleeps and smithay's DrmCompositor shortcut (no gain measured).
- 2026-12-22 Moving the mouse costs ri3 less: a motion within a window 40 % fewer instructions of ri3's main thread
  (headless-gpu, 17.0 k → 10.2 k; with 45 windows elsewhere 20.5 k → 14.0 k), a second of sweeping over five windows at
  1000 Hz 30.3 M → 23.5 M, a change of window by the mouse 1.8 % fewer with five windows and 10.6 % with fifty. The
  surface under the pointer is remembered while nothing changes (commits, subsurfaces, layer surfaces, X11 menus,
  outputs, a new layout; not while locked, prompted, captured, with menus or an input method; debug builds check every
  hit), and so is its output. A change of focus by the mouse takes the layout before with the new focus, no longer
  sends the window a second `wl_pointer.motion` right after `enter`, tells hidden windows nothing when nothing changed
  for them and writes only `_NET_CURRENT_DESKTOP` for X11 apps (ewmh.sh compares it with the real i3). From Gemini 4
  Neon's work, reviewed by Opus. Left out: skipping `space.refresh()` after pictures and layouts that move nothing (it
  missed X11 menus moved by their app), a lookahead in `push_window` (~1 %) and shortcuts under 0.5 %.
- 2026-12-22 A restart holds the desktop half as long: `tests/perf/restart.sh` (new: in the VM on the udev backend,
  from the old ri3 leaving to the new one's first picture) simple 72.9 → 39.2 ms, realistic (titlebar icons, X11,
  Chromium, a hidden workspace) 98.0 → 52.7 ms; a key pressed meanwhile reaches the terminal after 52–55 instead of
  73–99 ms. ri3 opens the input devices in a thread of its own while the apps come back (and knows them at once, so a
  mouse moved during the restart is caught up too), compiles the keymap once before the old ri3 leaves, asks for the
  titlebars' icons right away and looks for unknown bars once the desktop is back; ri3-session (from the next login)
  no longer sends a client the keymap it has (Xwayland, GTK, Chromium: realistic −12 ms). Under the ri3-session running
  now: 38.7 and 61.4 ms; an old ri3 under the new ri3-session works too. From Gemini 4 Neon's branch, reviewed and
  partly rewritten by Opus. Left out: ri3-session deferring input devices (a ri3 from before would wait 5 s for each),
  the render-node renderer and GBM in a thread (Later), a hidden-window change (not reproducible) and four keeper
  changes without a measured gain.
- 2026-12-22 Measured again against i3 on `main` (`latency.py`, all six kinds of apps, and `monitor.sh`): ri3 does less
  work than i3 for every operation except under the CPU renderer with X11 apps (Xwayland without glamor copies every
  picture) and a swap of two xfce4-terminals (no opaque region, so blended); on the GPU it is below i3 there too, and its finished picture is as quick or quicker except for resizes of
  foot and xterm (7–9 ms, i3 4–5) and gtk3-demo's float (12.7, i3 8.1). The first change of a resize stays later on
  purpose (6–12 ms, nothing half-drawn). On the VM's 60 Hz monitor ri3 shows the first change after 21 ms, i3 after 9
  (tearing, which the VM cannot do). README, tests/perf/README and the baseline are new. By Neon.
- 2026-12-21 The e2e scenarios that failed in full runs and passed alone. `drag` was ri3's: an X11 app dragging onto a
  Wayland app heard whether the drop was taken only in answer to its last motion, so where the Wayland app answered
  later (busy, or the pointer stopped) the X11 app gave up and the Wayland app got an empty drop; the smithay fork's XDND
  proxy now tells the source whenever the target's answer changes (new check with a GTK window that answers 0.5 s
  late: 2 of 2 failed before). `agent-mcp5`'s `pace` (one full run in three) was Chromium's: a page that drew its
  canvas before Chromium showed its new window is hidden for a moment and gets the canvas back empty (`contextlost`,
  `contextrestored`); ri3 tells the window nothing then (traced), and the test pages draw again. `waited-frames` (one
  run in two): ri3 saw the client that answers in 20 ms answer after 34 ms under load, and the next layouts did not
  wait for a window that slow; it runs with long waits now, and the debug log says when a window turns slow or quick.
  The rest were tests that assumed a pace: `bar-crash` killed ri3 before it told ri3-session it was ready (which ends
  the session), the forged oversized XDND type list stayed on the real source, x11_clients' replays sent a command
  before ri3 managed the window, and `app-shortcuts`, `answers`, `input`, `immediate-resize` and `agent-mcp6` paused
  instead of waiting. Since: 11 full runs, 9 without any failure, and 6 on the GPU. What is left is in Later. By Opus.
- 2026-12-21 Opening a window is quicker: xfce4-terminal 60.7 → 58.1 ms to its finished picture (i3: 61.2), gtk3-demo next
  to a terminal 29.8 → 25.1, foot's p95 26.2 → 22.8; in the recordings xfce4-terminal opens in 2 frames instead of 3
  (82 → 66 ms) and Chromium in 4 instead of 5 (124 → 110 ms). A new window that drew ahead hears of it before ri3
  copies the other windows' buffers for the layout; the commits a layout held back count as one picture, so the window's
  next one may still come at once; and a window that opens on a shown workspace counts as an action of its own unless
  frames already answer one, so an app that opens its window more than 100 ms after the key (GTK, Chromium) shows it at
  once too (docs/development.md). `exec` alone no longer lays out the tree and saves the state, a new client is not
  traced back to an agent session while there is none, and a window's first picture no longer copies its title. WM
  instructions per open 3–9.5 % fewer. The suite has `open-close` (a terminal opened and closed 5 times a second: ri3
  about 42 ms a second and 220 wakeups, i3 with Xorg 114 and 1970). Still behind i3: the first change of
  xfce4-terminal (56 against 20 ms, where i3 shows its empty window) and gtk3-demo alone (129 against 94), both
  GTK's own start before it asks for a window. By Gemini 4 Neon.
- 2026-12-21 A picture of a video costs ri3 and ri3-session 17 % fewer instructions and a wakeup less (`frame_cost.sh`:
  388 → 320 k a frame; ri3 252 → 222 k, ri3-session 32 → 9 k user and 48 → 36 k kernel). The buffer's release goes out
  with the frame callback of the frame drawn in the same turn instead of in a message of its own; the next picture of a
  window of the same size, geometry and bounding box no longer makes ri3 look for its outputs again; a stream of
  pictures has its background color sampled four times, then at most every half second; smithay's damage tracker
  keeps its elements' states when they stay where they were and draws with the geometry it found (fork: two commits,
  see docs/smithay.md); ri3-session passes the messages of every picture without taking them apart and, after a turn
  of a client's messages, waits for what epoll has (debug builds check that nothing changed unnoticed). In the VM,
  paired with main twice: `video-window` 309 → 278 wakeups a second, ri3-session 7.6 → 3–4 ms a second; the mouse over
  a terminal ri3-session 19 → 14–15 ms a second. Found by Gemini 4 Neon, reviewed and partly rewritten by Opus (a
  subsurface whose role ended could have left a window's outputs stale). Left out what measured nothing (idle
  inhibition only at refresh, `has_held_shm`, `send` without descriptors, foldhash for shm textures, GLES upload
  state, small shortcuts). Neon's 33 ms a second for `pointer-terminal-1000` was the host: its build measured 60 and
  46 next to main's 62 and 63.
- 2026-12-21 X11 apps are measured by the efficiency suite and cost less: `pointer-x11-1000` (the mouse over xterm),
  `typing-x11` (into xterm) and `video-x11-window` (`mpv --vo=x11`), with Xwayland counted on ri3's side and profiled
  by `--profile`. The pointer's target no longer looks up its X11 window at every motion, only for a drag
  (`pointer-x11-1000` 94.1 → 90.1 ms a second); smithay's `send_keymap` span, at every key press and release, no
  longer formats the whole X11 window that has the focus (`typing-x11` 18.2 → 17.1); a visible X11 window that waits
  for its frame callback gets its buffer back when the frame draws it, in one message with the callback instead of two
  (`typing-x11` 165 → 147 wakeups a second, `video-x11-window` 337 → 282, ri3-session's and Xwayland's a third
  fewer). Paired with main 3 times each. Still more than i3 on Xorg, in `known`: the mouse 91 against 67 ms a second
  (three processes wake for each event instead of two), typing 16 against 3 (each frame's atomic commit and the
  renderer's setup in the VM), a video 108 against 27 (without glamor Xwayland copies each frame from XShm into a
  wl_shm buffer, then ri3 into a texture; Xorg copies it once). By Gemini 4 Neon.
- 2026-12-21 Switching workspaces and focus among many windows costs ri3 a tenth less: with 50 windows (headless,
  drawing with the GPU) a workspace switch 5.74 → 5.11 M instructions of ri3's main thread, a change of focus 2.93 →
  2.63 M; a video frame 253 → 247 k. The tree no longer lays out every workspace again when only the focus or the
  workspace shown changed (debug builds, so all tests, check every skipped layout against a full one), finds windows
  by an index and searches for fullscreen containers only while there are any; surfaces are told their output's scale
  only where it may have changed; and smithay's damage tracker skips subtracting opaque regions that did not change
  and checks elements against them more cheaply (the same rectangles, tested on 200 000 random cases). From Gemini 4
  Neon's work, reviewed by Opus, who fixed two bugs in it: a tab brought to the front kept the borders and gaps of the
  one before with `hide_edge_borders smart`/`smart_no_gaps` or `smart_gaps on`, and a subsurface that joined its
  window after a layout could keep another output's fractional scale (unit test, e2e `scales`). The rest of Neon's
  commit (hash maps for titlebar texts and icons, keysyms resolved at config load, shortcuts in the layout's walks and
  in foreign-toplevel updates) cost more than it saved. The suite's CPU times in the VM move more than this between
  runs of the same build.
- 2026-12-21 Idle costs ri3 one wakeup less per change of the bar's clock: a frame on a monitor that showed none in its
  last four refreshes, that nobody waits to hear about (no presentation-time feedback, lock, followed change or
  answer), no longer wakes ri3 when it is flipped; ri3 reads the flip when it wakes up anyway and watches flips again
  as soon as a frame has to wait for one (`unwatched_flips` in `ri3-msg -t frames`, VM scenario `quiet_frames`). The
  suite counted its own `ri3-msg -t frames` between two windows as ri3's (two wakeups, 0.4 a second at idle), which i3
  never had; `suite.sh --trace WORKLOAD` shows what woke each thread. Paired with main 6 times (ri3 and ri3-session):
  idle 1.27 → 1.02 wakeups a second, many-idle 1.25 → 1.12 (out of `known`), dual-idle 1.80 → 1.38 (stays: llvmpipe's
  waits, VM only). monitor.sh unchanged (foot 20.4 | 22.9 → 20.4 | 22.7 ms). New baseline.
- 2026-12-21 Saving the state for the next ri3 (after every change of the layout, at most every so often) looked up
  each window's place among the windows of its app by going through all toplevels for every window, and each lookup
  by surface through all windows: with fifty windows 14.5 % of ri3's main thread in `many-switch`. Now windows are
  indexed by their surface and the places of an app's windows come from one pass; the saved file is the same. Found
  by Gemini 4 Neon; e2e restart scenarios and the VM's under ri3-session pass.
- 2026-12-21 Typing into xfce4-terminal redraws 2 megapixels a key (suite `typing`, `cast-typing`) because the terminal
  says so: VTE (0.84) invalidates its whole widget for every character, on Wayland (`wl_surface.damage(0, 27, 1901,
  1029)` for each key) as on X11 (the same under Xvfb alone, cursor blinking off; Xorg spends 74.5 ms a second on it
  too). ri3 redraws exactly what a client damages: foot gives 413 pixels a key in the same VM (llvmpipe 192 → 4.9 ms a
  second, `cast-typing` 352 → 6.5), and partial shm uploads and damage hold with scale 1.5 and rotation. Nothing to
  change in ri3; `typing` stays in `known` as the app's own (checked by Gemini 4 Neon).
- 2026-12-21 An agent's step into Chromium no longer waits 250 ms for its picture where `settle: "input"` says 50 (+40
  quiet): three frames in a burst gave a browser the window, the quiet of 220 ms and 4 s more of a renderer behind with
  its keys, and text typed into a page draws its own frames, so most steps paid it by chance (two frames: 50 ms, three:
  250). That window was from before the 5 ms a key and the AT-SPI check of typed text; now it is only where the app's
  answers came late (bursts). What it seemed to guard: agent-mcp4's 10 keys into a busy page never had it (one frame);
  keys that scroll a page are held by the quiet until the animation ends (e2e agent-mcp5 pace, new: each picture the same
  as one a second later); a search box's suggestions after 120 ms are in the default `reaction` picture, `input` shows
  all of the text. The quiet after frames follows the app's pace, no longer the agent's pauses between steps (emoji
  pictures 181–223 ms → 50). tests/perf/agent.py --browser batch(10+input): release p95 322 → 141 ms, debug 369 → 194 ms
  (settling 250 → 71).
- 2026-12-21 An agent's first steps in a fresh Chromium no longer wait 3.6–6 s for their picture (e2e `agent-mcp5`
  in full runs; alone about 0.4 s). A new Chromium window draws its tab's loading spinner at 60 Hz for a few hundred
  milliseconds, and three frames during the input made ri3 take the browser for a renderer working through a backlog,
  which waits for a frame after the last key. The steps' keys drew nothing (they clicked at (640, 20), Chromium's tab
  strip), so where the spinner stopped before the last key, as under load, the picture waited until Chromium redrew
  its page on its own (about 3.2 s later) or 6 s (`renderer_busy`); `wait_for_idle` too. Now only an app whose answers
  came late is waited for so; keys still in the renderer are covered by the 5 ms a key as before. With pauses between
  the steps: 3446/3506 ms → 250 ms; a scroll and then Shift (new check): 2.6–6 s → 250 ms. The ten steps (e2e and
  `tests/perf/agent.py --browser`) now type into the page's field.
- 2026-12-21 The agent-mcp scenarios no longer lose a Chromium window in full runs. Not one default profile for all:
  ri3 gives an agent session's Chromium a profile by the session's name, and all scenarios had one `$XDG_STATE_HOME`,
  so only `agent-mcp4` and `agent-mcp4-scaled` (agent_mcp4.py's session in both) shared one, and a Chromium of one
  opened its page as a tab in the other's window. Within a scenario a section closed its last Chromium window and the
  next started a new one at once, while the old browser still held its `SingletonLock` (10 of the new ones even in a
  run alone). Stopped as its window closed, the old one took the page and dropped it (no window: `page A opens`);
  10 ms later it said it was shutting down and the new one gave up (`SingletonLock: File exists`, exit status 21);
  stuck in its cleanup, it made the new one wait Chromium's 20 s. run-all.sh gives each scenario its own
  `$XDG_STATE_HOME` (/tmp/ri3-e2e/state/NAME), `launch_chromium` (agent_mcp4.py) waits, when the session has no
  Chromium window, until the one that holds its profile has ended, and app-shortcuts-chromium.sh waits for its
  Chromium's process before it starts it again. `fullscreen-video`'s "Profile error occurred" was a full /dev/shm: its
  profile is there, and the scenarios side by side fill 67 MB, more than Docker's 64 before 2026-12-19 (with 1 MB it
  shows every time). `restart-input` sent its keys to the X11 app half a second after the focus, which grabs the
  keyboard 100 ms after it, later under load: now once the app said it has the grab.
- 2026-12-21 A new window whose first picture waits for its layout gets that picture's shared memory buffer back
  before it draws ahead. ri3 lets such a window draw its next picture at once (`draw_ahead`: its frame callback before
  the layout is shown), but gave the buffer of the first picture back only when the layout was shown, so the window
  took another one for the next picture: GTK 3 a new buffer and pool, foot a second buffer it kept (next to a hung
  window 2 instead of 1). That was e2e `protocols`' `held` in full runs (its window's layout waited under load). ri3 now
  copies the first picture as it holds it back and gives the buffer back with the frame callback; the copy goes with
  the commit (`renderer/utils: Allow releasing the shm buffer of a held-back first commit before it is applied`). The
  same copy as before, only earlier: no more work, no wakeups. e2e `transactions`: a window that draws ahead next to a
  hung one said `held` 3 of 3 without the change.
- 2026-12-21 A new window that is later with its first picture than its layout waits keeps its monitor. ri3 tells a
  new window its monitor before its first picture (so that it draws it at the monitor's scale), and smithay's space
  took it away again while a layout showed the window without one: an empty bounding box inside an output counted as
  overlapping it, the window entered the monitor with an empty overlap and its surface, without a buffer, was left at
  once. Chromium as it starts got `enter`, `leave` and `enter` of its own monitor (WAYLAND_DEBUG, a ri3 that waits
  1 ms: the `leave` 2 ms after its configure); now one `enter`. The smithay fork puts an element with nothing to show
  on no output (`desktop/space: Put an element with nothing to show on no output`), ri3 tells a window its monitor
  until it has drawn, so one moved to the other monitor before its first picture goes there at once, and the commits
  of such a window redraw only the monitors that show it. e2e `shadow` (test_client shadow TITLE MS, late from the
  start): 3 checks failed on main.
- 2026-12-21 A window is only on the monitors that show it. Chromium leaves 10 px around its window for its shadow,
  also when tiled, and smithay's space made a window enter every monitor its buffer reached: at the left edge of the
  right monitor or in the `fullscreen` command's fullscreen Chromium had `wl_surface.enter` of the left monitor for as
  long as it was there, and going fullscreen by itself an `enter` and `leave` of it for the frames where a layout that
  stopped waiting showed its old buffer in the new place. It also counted there: its commits redrew that monitor, that
  monitor's frames sent it frame callbacks, and its popups could be fitted to it. Nothing of it was drawn there (each
  monitor draws only its part of the layout). ri3 limits each window to the monitors whose part of the layout shows it
  (smithay fork: `Space::set_element_output_clip`). e2e `shadow` (test_client shadow, Chromium's margin in magenta,
  every frame of the other monitor recorded): 6 checks failed on main; real Chromium 159 no longer gets the left
  monitor. Chromium's "press Esc" notice, which e54cd7e saw moved to the middle by that enter and leave, stayed in the
  middle in 42 of 42 runs with and without the change.
- 2026-12-21 A frame of an app costs ri3 a quarter fewer instructions: 330 000 → 252 000 per frame of a video
  (tests/perf/frame_cost.sh, new: headless under ri3-session, protocols_client video playing as mpv does with wlshm;
  the kernel's part and ri3-session unchanged). smithay finds user data and cached states by their TypeId instead of
  asking each, hashes element ids and renderer contexts with foldhash instead of SipHash, its damage tracker asks each
  element for its geometry once, and Space::elements_on_output goes through a monitor's windows without collecting each
  one's monitors. ri3 finds a picture's background color without comparing its 81 samples with each other (26 000
  instructions a frame of a video), looks decorations up with foldhash, runs space.refresh() after commits instead of
  after every request and vblank (mpv asks for each frame callback in a message of its own), looks for fifo barriers
  only once a surface uses fifo, and a window that draws again no longer counts as a change of the tree. In the VM
  (paired with main 4 times by the agent, 3 by the lead) video-window 62 → 60 ms a second, scroll-chromium 33.9 →
  33.3, video-fullscreen and typing within the noise: there the copy into a texture is 42 % of ri3's main thread,
  llvmpipe and vkms a sixth, ri3's and smithay's code a quarter (tests/perf/README.md). The fork's commits:
  docs/smithay.md. Also: the suite's idle windows are whole changes of the bar's clock long and its first change is in
  the warm-up, so `idle` no longer fails by the clock's phase (the daily suite of 2026-12-21, `--quick` now and then).
- 2026-12-21 Moving the mouse costs less than on Xorg: pointer-terminal-1000 77 → 64 ms a second (paired with main 3
  times by the lead and 4 by the agent; Xorg 76), pointer-desktop 36 → 31, at 125 Hz within its limits now (17.4, Xorg
  18.8). ri3-session waits with epoll instead of ppoll over all its sockets at each event, reads only the socket that
  has something and passes the pointer's motion on as it came (its part 30 → 20); ri3 makes six system calls fewer per
  turn of its event loop: calloop's polling waits with epoll_pwait2 (vendor/polling, back to the timerfd where the
  kernel or a seccomp filter does not know it), and the watchdog no longer sets and stops its timer at every turn.
  ri3-session also lets go at once of a client that hung up between two ri3s, instead of turning at full speed until
  the new one is there. The 8 bytes to the bar every few seconds are wl_buffer.release after each change of its clock:
  needed. New suite baseline; --profile also samples ri3-session. Works with the ri3-session of the last login and the
  other way round (e2e restart-windows-old, and the restart scenarios with RI3_PROGRAM set to main's ri3). The
  ri3-session part takes effect at the next login.
- 2026-12-20 Dragging and the mouse: a floating window dragged with the mouse is laid out once per picture instead of
  at every mouse event, and the window under it no longer gets an enter and a leave at every event (i3 grabs the
  pointer meanwhile); one resized with the mouse waits for the size before. The tree looks containers up without
  SipHash and no longer searches it for fullscreen windows per window and per mouse event (a layout of 50 windows 530 →
  15 µs). In the VM, paired with main: drag-floating ri3's own work 140 → 46 ms/s, the terminal's 43 → 1, wakeups 4150
  → 1140; pointer-terminal 87 → 77 (Xorg 76), pointer-desktop 53 → 35. smithay upgrades only the focused client's
  pointers at each motion. ri3-bar draws into the buffer it had (idle 2.2 → 2.0 wakeups a second). llvmpipe's time
  during a drag went up in the VM, but already with the commit that only made look-ups cheaper: not more work (see
  tests/perf/README.md). The first step of a drag was drawn up to a frame late because its layout was put off: fixed,
  found with the new drag and resize of `tests/visual/record.py --mouse`.
- 2026-12-20 Layouts waiting for windows: X11 apps that announce `_NET_WM_SYNC_REQUEST` and never answer no longer
  stay at their old size for half a second at every resize: after one missed answer they are asked but not waited for
  until they answer again (smithay fork; e2e `x11-sync`: 502 → 4–7 ms). A window a layout waits for that draws without
  pause and answers late (video, a game) draws two pictures at once, then at its monitor's pace until shortly before it
  was last ready, so its answer comes as soon as before: for a client 20 ms late, pictures per answer 82 → 22, CPU over
  40 resizes client 291 → 140 ms, ri3 1195 → 645 ms (e2e `waited-frames`). e2e `fences`' flake was the test's twice
  (a hold that outlasted 2 s on a busy machine, `hold` reaching the client after the resize). Resizing next to xterm
  is 8.8 ms (p95 9.9) now; the 38 ms predated holding xterm's commits. Perf suite: 0 problems.
- 2026-12-20 X11 drags and clipboard against buggy and hostile apps (GPT-6 Sol): an X11 owner that never sent the last
  INCR chunk kept a Wayland app's paste open for good, an X11 reader that never took its data kept the Wayland writer
  open; both now close after 5 s without progress on either side (as wlroots), and the timer goes with the transfer, so
  a paste wakes nothing later. Forged `XdndEnter/Position/Leave/Drop` from another window or not at the drag's target
  are ignored, `XdndTypeList` is read up to 256 types. Regressions in `tests/fuzz/x11_transfers.py` and e2e `drag`.
- 2026-12-20 The agent at a window with a typed secret: `wait_for_window`, `expect_focus` and a batch's `if: window` find
  it by its title as soon as its page is gone, as `windows` shows it (it timed out after a login); a title that may hold
  the secret never matches, not even by how long the wait took. A picture needs no new look at the pages while nothing
  was drawn and the guards and the focus are the same (debug: 27 → 13 ms after a login, 51 → 40 ms while covered).
  "went away with its app" names the window as the tree does. e2e `agent`'s flake was ri3's: an input action's events
  went to the apps only at the end of the loop's turn, after its reply; now before it (a test forcing the order failed
  4 of 4 times before).
- 2026-12-20 Checked again from Later: the accessibility bus after logging in to X first, then to ri3, is the session's
  own (fixed 2026-12-18; the VM scenario `display_manager_after_x11` now covers the developer's way through LightDM);
  a window hidden by an empty buffer stays hidden across a restart (fixed 2026-12-18, e2e `restart-windows`).
  Chromium's "press Esc" off center in tabs is Chromium 159's race: ri3 gives the whole monitor in its first configure
  (checked in e2e `fullscreen-state`); `--enable-features=AsyncFullscreenWindowState` makes Chromium wait for it.
- 2026-12-20 MCP round 8: typed text is checked exactly (the check had left out all but letters and digits, so
  `-27.50` that a digits-only field made `2750`, or `!?!` it refused, let Return through); `verify: "formatted"` lets
  a field add spaces, brackets and separators between what was typed, never drop a character; `verify: false` skips.
  Every `set_text` (and Return after text in a browser) says `verified`: `exact`, `formatted`, `unreadable`,
  `skipped`. `settle_reason` only where the picture did not settle. Finding and clicking on long pages: the search
  ends at the best possible match, and a browser is asked once for all elements of a role (`Collection.GetMatches`):
  a click at the end of the Wikipedia article "Wrocław" 925–1474 → 91–309 ms, `wait_for_element absent` there no
  longer times out. `timings: "summary"`. Test: e2e `agent-mcp8` (71 failures with main before).
- 2026-12-20 MCP round 7: letters the layout lacks, typed into an X11 app, came as digits (`Zażółć` → `Za1234`): ri3
  put its keymap back right after the keys, and an X11 app looks a key up in the X server's keymap only when it
  handles it. Now the temporary keymap stays until the X11 window answered two `_NET_WM_PING` sent after the keys;
  text that needs it is refused (`x11_unsupported`) where a window cannot answer (xterm). The developer's `wtype` into
  an X11 window typed digits even for ASCII, for the same reason and because Xwayland did not load its keymap (no
  `interpret`, so `xkbcomp` left out the compatibility map); both fixed, a real keyboard never waits. Return goes only
  where a browser field shows exactly the text expected (no more `contains`), and `set_text` checks the value it set by
  default (`verify: false` turns it off, `verified: false` where it cannot be read). One wait for the renderer for the
  same keys (a screenshot after a `wait_for_idle` that gave up waited 2 s more). `elapsed_ms` in every reply, step
  times with `timings: true`. `zoom` in Chromium was not slower (p50 ~1 ms); screenshots take 11–15 ms while a window
  with a typed secret is guarded (Later). Test: e2e `agent-mcp7` (47 failures with main before).
- 2026-12-20 The four e2e failures once in 8–13 full runs: two were ri3's. A Wayland window that got `floating enable,
  resize set …, move position …` before it drew (`for_window`, or a window shown again by session management) was
  given the size of its first picture and centered, whatever the commands said; now a size or a place a command (or
  the mouse) gave it stays. An agent's input into a window whose app ended in the same turn of the event loop got a
  `window_gone` without the window's name. Two were tests that stopped another scenario's portal (`pkill -f`) or
  deleted its locker's unlock file; ri3's lock was right.
- 2026-12-20 X11 clipboard transfers in pieces (INCR) and XDND drags, also from a buggy or hostile X11 client
  (`tests/fuzz/x11_transfers.py`, run by `tests/check.sh`; e2e `drag`): pasting a few MB from an X11 app into a Wayland
  one ended after 96–164 KiB (each piece was acknowledged twice, the second time erasing the next one), now 3 MB
  arrive in 0.11 s byte for byte (Wayland → X11 0.06 s); an X11 owner that vanished in the middle left the Wayland
  app waiting forever, now it ends within 2 ms; an X11 app that never takes the pieces made ri3 hold the whole
  clipboard (12 MiB → +14.7 MiB), now it waits for it (+2.3 MiB); a forged `XdndDrop` of another X11 client ended
  the real drag without its data. All in the smithay fork.
- 2026-12-20 MCP round 6: `set_text` on a field that does not take the focus (a disabled one) typed into the field
  focused before and said it worked; now `focus_element` and `set_text` go on only once the tree shows the focus on
  the element (else `disabled`, `not_focusable` or `focus_unconfirmed`, no key sent), and `click_element`,
  `select_option` refuse a disabled element. The end of a long real Wikipedia article is found (its content is in a
  container the size of the window at the top of the page, which Chromium does not mark showing; `elements` ~1 s,
  `wait_for_element` 96 ms). Pinned AT-SPI actions work in Chromium Incognito (frame "TITLE (Incognito)"). After
  `Ctrl+L` into a browser `type` waits until it acted on it, and Return right after typing waits until the field shows
  the text, else `text_unconfirmed` and no Return (it had gone into the page's field). Only a wait whose condition did
  not hold at its start confirms the renderer, or one with `confirm_renderer: true`; a skipped step says why
  (`condition_false`, `tree_incomplete`). A new floating window that sticks out of its monitor is fit onto it, its
  title at the top: GTK put a Save As that kept its size from a larger monitor 68 px above the screen, as it would under
  i3 (an allowed difference in i3diff, in docs/moving-from-i3.md). Test: e2e `agent-mcp6` (31 failures with the
  ri3-agent before).
- 2026-12-20 The tests that failed in full runs and passed alone (13 full runs, 5 on the GPU, before 0–3 failures
  each): three were ri3's. A command of the user (a key, `i3-msg`, an agent's `i3_command`) is saved at once, also
  right after another save, so a crash right after two `mark`s no longer loses the second (e2e `restart`; drags and
  what apps do still wait 100 ms). A killed agent session whose supervisor's main thread ended while another thread
  had not counts as stopping, so a new session of that name waits for it instead of ending at once (e2e `session`).
  `--no-xwayland` leaves the agent sessions of that ri3 without X11 too, and the portal scenarios run without it: a
  full run had taken all 33 X display numbers, so `a11y`'s session got no Xwayland. The rest were tests that assumed a
  pace instead of waiting for a condition (`agent-mcp`, `immediate-resize`, `fcitx`).
- 2026-12-20 The bar died at a restart (07:00, session locked, monitors off): after a restart `ri3-session` gives
  each window, panel and lock surface of an app that stays its size again and acks it for the app, but waited at most
  1 s; a surface whose size came later was let go unacked, and the bar's next commit with a buffer was a protocol
  error. Now such a surface is marked late and `ri3-session` holds back its buffers (and a lock surface's commits)
  until its size comes; normal windows could have lost their app the same way, a locker would have left a black
  locked screen. ri3 says Ready only once its input devices are open (that 1 s started too early). Works from the next
  login: `ri3-session` is not replaced by a restart. And ri3 starts a bar that ended by itself again (at most every 5 s,
  not after 3 ends in a minute, then a message), unlike i3; a bar taken over from the previous ri3 is started again
  even when it was killed by hand, as ri3 cannot see how it ended. Tests: e2e `restart-bar`, `bar-ends`, VM
  `restart_late_bar`.
- 2026-12-20 X11 clients fuzzed through Xwayland (`tests/fuzz/x11_clients.py`: ICCCM and EWMH properties with
  garbage, map and destroy storms, reused XIDs, override-redirect, client messages, selections): a negative minimum
  size in `WM_NORMAL_HINTS` (smithay fork) and a minimum of `i32::MAX` on a floating window (ri3-tree) panicked ri3;
  both fixed, the cases run in `tests/check.sh`.
- 2026-12-20 `immediate_resize` made right: the empty part of a resized window is filled with its own background color,
  sampled when it committed (no smeared gradient), and its contents stay at the edge that did not move (no flicker);
  X11 commits are held there too; hidden windows get their new size after the visible ones drew. Measured against the
  waiting layout on a monitor with vblank it made the finished picture later, so the default stays (see Next 1). A new
  window slower than 30 ms is shown in its app's background color instead of black. Nothing slower than `main`.
- 2026-12-20 Wayland protocols fuzzed from a client (`tests/fuzz/wayland.py`: 57 globals, every request, seeds and
  shortest cases replayed): four ways one app could take the whole desktop down are fixed, a screencopy region of
  `width=INT_MAX` (overflow), an icon changed after it was set, a virtual keyboard map shorter than it says (SIGBUS in
  xkbcommon's mmap) and a layer size above `i32::MAX` (the last three in the smithay fork); and an agent session's app no
  longer gets `security-context`, through which it could have made a socket of its own.
- 2026-12-20 The proofs of the security scan are e2e tests (`portal-direct`: six direct calls to the portal backend
  get `AccessDenied`; `agent-origin`), and an app of an agent session started more than 64 processes deep was taken for
  the user's and saw the host's screencopy (the walk up its parents stopped after 64): it now goes up to the end.
- 2026-12-20 What the bug hunts left open: bars at scale 1.25 reach the edge (smithay's layer map rounded the output
  size down where the space rounds up); an X11 window gone right after it was paired, or withdrawn while fullscreen, no
  longer leaves a pending pairing or its fullscreen state behind (smithay); `[criteria] focus prev sibling` onto a
  hidden workspace moves the tree's focus as in i3 but gives the keyboard to no hidden window; i3diff seeds up to 6000,
  outputs.py seeds 20020 and 28573 (workspaces of new monitors in creation order, scratchpad windows rescaled once per
  output change); GTK 4 in the dev image and in `restart-apps`; a frame that found the GPU taken by another VT while
  drawing is no warning. `restart-apps` losing keys after a restart during a drag was the test.
- 2026-12-20 Monitors that come and go, and restarts with real apps (`tests/fuzz/outputs.py`: plugging, unplugging,
  wlr-randr, DPMS, windows, commands and restarts at random, compared with i3 on Xvfb with RandR monitors; e2e
  `restart-apps`: foot, xterm, xfce4-terminal, GTK on Wayland and X11, Chromium, two monitors, restarts with a menu, a
  dialog, a drag, fullscreen open): 11 bugs fixed. Workspaces assigned to a list of outputs start on the right one when
  several monitors come at once (a dock); a monitor turned upright turns its workspaces; wlr-randr and kanshi settings
  survive a restart; an app's windows do not trade places or come back as new after a restart when one was hidden; a
  workspace taken over by a new monitor leaves no second one with its number; tiles reach the edge at scale 1.25; a
  floating window in a tabbed or stacked container no longer shrinks by 22 px at each redraw; a window assigned to a
  workspace opens next to its focused parent (i3diff seed 2722). Seed 3031 is an i3 bug (`kill client` closes one window).
- 2026-12-20 MCP round 5: a batch pinned to a window with `allow_dialogs` acts only in dialogs of that window (transient
  for it, also through another dialog), not in those of another window of the same app (it renamed the file in the Save
  As of a second Mousepad window); keys into a browser are waited for 5 ms each as a queue, kept across `wait_for_idle`
  and confirmed by a wait for their result (no jump at 400 keys: 398 keys 1925 ms, 402 keys 1943 ms; an ordinary batch
  of a dozen keys into Chromium 6 s → 0.27 s, a regression of round 4); `select_option` refuses a disabled option at
  once; the accessibility tree is read what is on the screen first, so a visible element of a large page is found;
  typing over a selection with emoji is confirmed (Chromium's selection ends are wrong after a character outside the
  BMP); batch steps with real conditions (`if`); `document: true` in every selector. `zoom` was not slower.
- 2026-12-20 ri3 against the real i3 on random commands and windows (`tests/fuzz/i3diff.py`, seeds 1–3600: 2396 the
  same to the end, 1202 up to an allowed difference, each with the line of i3 that explains it): over 30 differences fixed,
  among them a panic when a tab closed while its layout waited, a dialog of a window in the scratchpad that opened in
  the hidden scratchpad, an X11 dialog shown again that crept down by its titlebar, `window::focus` and `mode` events
  in i3's order, `for_window` rules that match a title set after the window opened, gaps of a workspace named by number,
  and the tree laid out in the middle of a command where i3 does it (`move` then `resize set` in pixels). The allowed
  differences Neon added were reviewed: two were bugs of the tool, the rest narrowed. `tests/fuzz/cases/` replays the 11
  shortest cases.
- 2026-12-19 Less work than before where the efficiency suite found ri3 doing more than i3: no frame for a commit
  that changes nothing on the screen (Chromium redraws a corner of its shadow after each change of focus: frames a second
  28.7 → 20.3 switching the focus, pointer over windows 29 → 20 redraws a second), and drawing with the processor copies
  opaque windows instead of blending them (foot, millions of instructions: tab switch 10.1 → 3.0, workspace 10.3 → 3.3,
  open 30.8 → 21.3). Both in the smithay fork. `pointer-terminal-125` was no regression (the same wakeups, noisy CPU
  time); `terminal-flood` and `pointer-desktop-1000` are out of `known` since shm buffers go back at once.
- 2026-12-19 MCP round 4: a batch pinned to a window with `allow_dialogs` acts where the focus is, in that window or
  its dialogs, never behind them (it typed a Save As name into the document); `settled: true` after thousands of keys
  to Chromium only once its renderer surely took them (`renderer_unconfirmed` otherwise); AT-SPI places of pages at the
  session's scale; typing over a selection is confirmed (was `renderer_busy` after 1.5 s, now 0.2–0.4 s); `<select>`
  values. New: `wait_for_state`, `wait_for_element` with `absent`, `select_option`, `scroll_into_view`, `elements` of
  only the page, `optional` steps, `compact` by default. Typing into a browser lost 3–4 ms in round 3: back.
- 2026-12-19 Layouts, tabs and new windows catch up with i3 (finished picture, ms, i3 | before | now): xfce4-terminal
  resize 31.8 | 25.0 | 9.7, switch tab 10.0 | 8.9 | 5.8, to tabs 28.2 | 28.5 | 13.0, workspace 22.1 | 7.6 | 4.8; foot open
  17.8 | 34.7 | 20.7; gtk3-demo open 21.1 | 37.9 | 22.4. What windows draw in answer to a key or command tears for up to
  eight frames and comes in one frame for all of them; hidden windows learn they lost the focus after the layout is shown
  (X11 ones before, or GTK showed its unfocused look when its tab came back); where a window has not drawn its new size
  yet, its background color fills the rest instead of stretched edges; `immediate_resize enabled` shows layouts at once
  like X11. Also: the VM's `restart_apps` and `crash` read the last ri3's log and went on before the new one ran (fixed
  in the test); `./dev` has a 512 MB /dev/shm (screenshot, rofi and move ran out of Docker's 64 with grim's buffers).
- 2026-12-19 Apps do as little under ri3 as under i3: ri3 copies what changed of an app's shared-memory buffer when it
  is committed and gives the buffer back at once (like weston, wlroots and mutter); before, the buffer came back only
  with the next one, so GTK 3 and foot took a new buffer, mapped and cleared, for nearly every frame (2000 page faults
  for a focus change, under i3 below 1). xfce4-terminal, the whole desktop in M instructions (i3 / before / now): focus
  50 / 65 / 50, switch tab 95 / 119 / 79, switch workspace 104 / 91 / 64; a tab switch's finished picture 18.5 →
  9.2 ms. Opening a window still costs GTK's Wayland start-up (theme, cursors, keymap), not ri3. smithay fork.
- 2026-12-19 MCP round 3: a picture with `settled: true` from Chromium is no longer older than the keys typed (its
  browser process answered before the renderer had taken them: settling now watches the renderer, and big bursts into
  a browser field are checked by the field's character count through AT-SPI, from the count before typing); when that
  cannot be confirmed, `settled: false` with a reason, quickly (a field with `maxlength` took 6 s); a batch stops with
  `window_gone` when the window it typed into goes (the rest went into another window), not when a dialog closes or
  the focus just moves; `target_window_id` pins a batch also for the pointer; an X11 app that quits no longer makes
  the batch wait 10 s; `wait_for_element`, `wait_for_value`, `compact`, a batch checked before it runs.
- 2026-12-18 A Vulkan app (vkcube) could stall for good: a FIFO barrier released by a frame drawn at the end of a loop
  turn was let in by an idle callback that calloop had already run, and nothing woke the loop again; the hidden
  windows' 1 Hz timer used to hide it. Released barriers are now let in at the start of the next turn, and the loop is
  woken once if a frame released any (no timer). e2e `pacing` has a test for it.
- 2026-12-18 ri3 does less for each operation: IPC events are built only for types somebody subscribed to and written
  straight into the buffer, in i3's key order (checked against i3 4.25.1, a golden test keeps it); no allocations in
  criteria matching, tree walks, titles and decorations; fewer GL calls (no redundant `eglMakeCurrent`, cached FBOs, no
  fences within one context, GL state kept, smithay fork). ri3 now allocates 21–88 % less than i3 for every operation
  (switch workspace 2306 → 288, i3 638); on the GPU swap 0.70 → 0.56 ms CPU, switch workspace −7 to −19 %.
- 2026-12-18 Idle means no wakeups, like i3: ri3, ri3-session, ri3-bar and Xwayland 0 a second (were 1.2, 0.4, 0, 0).
  The hidden windows' timer fires only for a frame callback or FIFO barrier that waits; the session no longer pings ri3
  every 5 s: ri3 tells it when one turn of its loop takes over 3 s (also for keys), and a stopped or ended ri3 is seen
  through SIGCHLD (signalfd) and a pidfd; an older ri3 is still pinged. `latency.py --check` has an idle wakeup budget.
  The live session's ri3-session predates any hang watch: from the next login on.
- 2026-12-18 A wait of the agent for an app's answer no longer keeps the session's event loop turning: `wait_for_idle`
  on an app that answers 1.5 s late cost 86 000 turns and 1.5 s of a core, now 11 turns and nothing measurable. The
  waits' timer is due when something can change by time alone (the timeout, the end of the quiet, input that stops
  counting as recent), answers are events. `ri3-msg -t frames` says how many turns the event loop made (`turns`);
  e2e `agent-timers` fails above 50 a second while it waits.
- 2026-12-18 Moving the mouse costs ri3 much less (reported with a video): a move only commits the cursor plane, no
  longer the whole picture, with the cursor's buffers cached (smithay fork); focus that follows the mouse changes
  colours without a layout transaction; no allocations per motion event; nothing saved while the mouse moves. In the VM
  (ri3's CPU, 2.7 s of motion): 1000 Hz inside a window 84 → 59 ms, across windows 172 → 80 ms, under ri3-session
  across windows 245 → 143 ms; the efficiency suite's `pointer-terminal-1000` 128 → 41 ms a second.
- 2026-12-18 MCP: the accessibility tree (AT-SPI: list, click and fill elements by name in GTK, Chromium and Qt) and
  typing secrets that the agent never sees (`type` with `from_command`, e.g. `op read`), after eight rounds of security
  review: a secret needs a target (the page's exact host, or a window), goes one character at a time with the field
  checked after each, never into X11 windows; errors say nothing of the page; while a secret may show, the windows of
  that process are masked in every picture (also `grim` in the session) and their titles hidden, without making
  anything wait (the first screenshot after logging in takes 25 ms).
- 2026-12-18 A standing efficiency suite (`tests/perf/suite.sh`, in the VM on the real `udev` backend): 21 everyday
  workloads (moving the mouse inside a window, across windows and over the desktop at 125 and 1000 Hz, typing,
  scrolling, a screen cast, a video windowed and fullscreen, dragging and resizing, switching workspaces, 50 windows,
  two monitors) for ri3 and for i3 on Xorg; CPU of all threads, wakeups, page faults, memory, frames, primary-plane
  redraws and pixels (`ri3-msg -t frames`). `--check` fails against i3, against budgets from the cost of a unit of work
  and against the baseline; `--quick` after changes to drawing, input or frame timing, the whole suite every night.
- 2026-12-18 MCP round 2: input goes at the pace of the app that takes it (each app confirms what it took; at most 128
  events ahead), so a batch of 5000 keys no longer kills a GTK app (1000 did, in 150 ms); a window that goes away fails
  the batch with `window_gone` and a picture instead of reporting success; text outside the BMP (emoji) waits for the
  text field, Chromium cut it to 16 bits when it came as keys; `wait_for_idle`, and Return after typing waits until a
  GTK dialog takes it (saving worked 1 time in 8, now 6 in 6); `settle: "input"` for a quick picture (72 ms instead
  of 287 for ten actions and a screenshot).
- 2026-12-18 Portals RemoteDesktop and InputCapture (libei, for remote desktop tools and sharing a mouse and keyboard
  between machines), after six rounds of security review: a banner with `[Stop]` while a session runs, `Super+Escape`
  ends it, nothing is captured while a key is held, remembered grants are signed and can be revoked, and a granted app
  cannot bring the desktop down (ri3's copy of `reis` in vendor/reis takes no file descriptors from clients and bounds
  what a client may queue). An app that keeps asking cannot take the desktop either, for every portal: one question at
  a time, refusals silence it for longer each time, Escape always refuses, Shift+Escape blocks the app until ri3
  restarts.
- 2026-12-18 The benchmark counts work, not only time: CPU time over all threads, instructions, cycles, cache and TLB
  misses, page faults, context switches, wakeups, allocations and memory, per operation and when idle, for ri3 with
  ri3-session and for i3 with its X server (`RI3_PERF=1 ./dev`, `./health --counters`). ri3 is not quicker by using
  more cores: it needs about half the instructions of i3 with Xvfb. `latency.py --check` against tests/perf/baseline.json.
- 2026-12-18 Restarts and saving: the layout is saved right after a change (at most ten times a second while dragging),
  not half a second later, so a crash no longer forgets it; a restart no longer holds the old picture for a second; a
  window that showed an empty buffer comes back with its contents; a stale accessibility bus from an X11 login is
  replaced at the first ri3 login. Gone from the log: `surface missing from known popups` (smithay fork), the zbus
  `NameLost` warning after agent sessions, calloop's `event for non-existent source` everywhere (timers are moved, not
  removed: also those of the agent's waits and of screen casts, after `./health` found it again while an agent tried
  the MCP; e2e `agent-timers`). Taken out still only where that is rare: a tray menu's hover, a dropped tab, an IPC
  client that stopped reading.
- 2026-12-18 MCP and `ri3-agent` quicker: a screenshot 272 → 13 ms, zoom 259 → 2, a batch of 500 actions 373 → 11 ms
  (keymap cached, IPC connections reused, the picture read straight from the session's framebuffer). `settled: true`
  now means a frame drawn after the action and quiet after it, no longer idle time from before. Batches can wait and
  check: `wait_for_window`, `expect_focus`, `wait_for_change`. `RI3_AGENT_TIMINGS_FILE` times each phase of a call.
- 2026-12-18 Browser tabs dragged out of Chromium become windows of their own and tile where they are dropped
  (xdg-toplevel-drag), drawing tablets with pressure and tilt (tablet-v2; a tablet clicks like a mouse in apps without
  tablet support), and GTK 4, Qt 6 and Firefox put their windows back where they were after a restart
  (xdg-session-management).
- 2026-12-18 X11 as on i3: dock windows (polybar, tint2, xfce4-panel) go to the dock area of their monitor and come
  back after it sleeps, `_NET_WM_VISIBLE_NAME`, X11 window icons from `_NET_WM_ICON` in titlebars (fetched off the main
  thread, only when shown), no defunct `Xwayland` child under ri3-session (smithay fork). tests/e2e/ewmh finds no
  difference from i3 left. A running X11 bar becomes a dock once it restarts.
- 2026-12-18 ri3's portals (screen casting, screenshots, global shortcuts) answer only xdg-desktop-portal, not any program
  on the session bus: a security scan showed a screenshot without asking, a screen cast from forged `restore_data` and
  another app's global shortcut.
- 2026-12-18 `fullscreen` (mod+f) keeps Chromium's tabs and address bar, as on i3: a Wayland window that a command made
  fullscreen covers the monitor without being told so; F11 or a video's fullscreen button is the app's own (the real
  state), Esc there returns to the command's. Kept over restarts. X11 windows as before.
- 2026-12-18 X11 apps answer about as quick as on i3 (xterm, finished picture): focus 17.5 → 1.9 ms (i3 1.4), workspace
  17.5 → 4 (2.6), tab 11.5 → 3.6 (3.6), split and float 22 → 8 (4.5), close 35 → 9 (5.4), open 50 → 20 (18). ri3 waits
  for X11 windows to draw a new focus like for Wayland ones, configures a new X11 window to its place before it is
  mapped (like i3), and holds back what an app without `_NET_WM_SYNC_REQUEST` commits while it redraws, a few ms at
  most (smithay fork). A closing X11 window no longer costs a frame. tests/e2e/ewmh waits for i3 to take a window.
- 2026-12-18 A change of focus, tab or workspace shows complete in its first frame: ri3 waits for the windows' new
  state until the last moment before the monitor's refresh (half a refresh at most where the frame tears). Finished
  picture headless 17 → 2–4 ms (i3 1.4–3.5), on a monitor in the VM 37 → 22–27 ms. Frames are drawn just before the
  refresh also after a pause, each monitor at its own pace, titlebars are drawn quicker, GTK 3 knows its monitor's
  scale at once. The first change on a monitor is still 21 ms against i3's 8 in the VM (vblank, software rendering):
  only tearing on the real GPU can close that, the VM cannot show it. `tests/perf/monitor.sh` measures from a key
  press to the monitor, for ri3 and for i3 on Xorg.
- 2026-12-18 X11 windows no longer flash black or show stretched stripes where they grow or open (xterm, GTK and
  Chromium on X11; on i3 the X server painted their background there): three fixes in the smithay fork, apps that say
  when they have drawn (GTK, Qt, Chromium, Firefox) are shown at a new size only then, and layouts wait for X11 windows
  like for Wayland ones. A stuck Xwayland can no longer hold ri3 up at a resize either.
- 2026-12-18 A restart no longer closes Chromium (it happened now and then): ri3-session answered a window's newest
  size itself and then let through the app's own answer to an older one, which smithay took for an error; and it
  brought Chromium's windows back in another order (icons), so ri3 mixed them up. ri3 drops such answers now, also
  under the ri3-session of the current login; ri3-session itself is fixed from the next login. Windows also keep
  their icons over a restart.
- 2026-12-18 X11 pagers, wmctrl and xdotool get i3's answers (desktops, sticky, closing, moving; compared step by
  step with the real i3), floating windows move by their own header bar, night light (wlsunset, gammastep), workspaces
  for other bars (waybar), Flatpak apps see only their own windows (`sandbox_allow` to allow more), capture of single
  windows (`grim -T`), touchpad gestures, wayvnc, games that ask may tear when fullscreen, dialogs float, the bell
  marks a window urgent, fifo and commit-timing. Workspaces for other bars, Flatpak isolation, pointer-warp and wl_fixes
  from the next login (they need the new ri3-session). Programs of agent sessions that reach the user's desktop get
  none of the protocols that watch or act for the user.
- 2026-12-18 Tearing for single changes (`tearing_on_input`, on by default): the first change after a key or mouse
  button press on a quiet monitor flips without waiting for vblank, like i3 without a compositor; anything that keeps
  changing stays in step. smithay's fork got the asynchronous flip (docs/smithay.md). Needs the developer's eyes: the
  VM's GPUs cannot flip asynchronously. Commands start without a shell when they need none (1.5–2.5 ms per window).
- 2026-12-18 README for people who see ri3 for the first time: what it is, screenshots, how it compares with i3, how to
  try it, honest limits. The rest of the docs split into running, configuring, troubleshooting and development
  (docs/development.md holds what README.md held for agents). Written by Gemini, checked against the code.
- 2026-12-17 ri3 builds on a fork of smithay (kaaboaye/smithay, branch `ri3`: today's master and two fixes,
  docs/smithay.md). Pasting 64 kB or more from a Wayland app into an X11 GTK 3 app works (it got nothing); smithay's
  hang when an X11 window is unmapped is fixed there instead of staying on an older smithay. Reported by ttser's agent.
- 2026-12-17 A stuck Xwayland no longer stops ri3 (it is ended, X11 apps lose their windows, a message says so);
  ri3-session replaces a ri3 that stops answering for 15 s (from the next login on); logging never blocks; no double bar
  after a crash right at the start.
- 2026-12-17 MCP and `ri3-agent`: `batch` (a list of actions in one call, ends with a screenshot), error codes,
  `session_status` and `wait_for_control`, `type` with `from_command` (e.g. `op read`) so secrets never reach the model,
  emoji in Chromium through text-input.
- 2026-12-17 Text could not be selected (and so not copied) in GTK 3 apps such as xfce4-terminal with `primary_selection
  disabled`: ri3 took the selection away. Now apps just do not get the protocol, like in sway. Windows of one size float
  also when they tell their size with their first picture (GTK 4; ttser's correction window). Reported by ttser's agent,
  with its patch.
- 2026-12-17 Portals GlobalShortcuts (keys that work everywhere, press and release: push-to-talk; the user agrees on the
  screen or with `bindsym KEY global APP SHORTCUT`), Screenshot and PickColor. Arch's Chromium needs a desktop file named
  `org.chromium.Chromium.desktop` for them, see docs/running.md.
- 2026-12-17 A program that stops reading ri3's events (a paused `i3-msg -m`, a hung i3ipc script, a stopped bar) froze
  the whole desktop; it is dropped after 10 s now, like in i3. A hanging systemd or D-Bus no longer keeps the monitors black
  at login. Found by the bug hunter.
- 2026-12-17 **Windows react as quickly as on i3**: nearly every change shows within 10 ms, also next to an app that needs
  150 ms to draw (it took up to 170 ms before). Windows are cut off at their tile. `tests/perf/latency.py` compares with the
  real i3, `ri3-msg -t timings` shows the running desktop. Still behind i3: see "Later".
- 2026-12-17 Agent sessions are ordinary windows on the current workspace, with a desktop of 1280×800 that is scaled into them;
  looking does not stop the agent. `type` loses and mixes nothing, sessions leave the user's services alone, `i3_command`.
- 2026-12-17 **Apps died at a restart after the monitor had been asleep** (all GTK ones, Chromium, Thunderbird), and the bar
  was missing after waking up. `ri3-session` brought the unplugged monitor back for the apps, and bars were never told that
  their monitor went. VM scenario `asleep`. Under a `ri3-session` from before this, ri3 refuses to restart then.
- 2026-12-17 The picture of what is dragged, drag and drop from and to X11 apps, Escape cancels it. Input methods
  (fcitx5 tried) and text from dictation tools: [docs/configuring.md](docs/configuring.md#input-methods-dictation-and-programs-that-type)
  says how. Remote desktops get all keys, Super+Escape takes them back; for X11 ones from the next login on.
- 2026-12-17 ri3 and ri3-session used 60% of a core together while Thunderbird was open: it repeats a request after every
  answer, and ri3 always answered. `tests/e2e/stubborn.sh`.
- 2026-12-17 A restart keeps the picture on the monitors; the next ri3 gets ready while the old one runs. Complete from the
  next login on, because `ri3-session` holds the seat now.
- 2026-12-17 Clicks and menus were 10 px off in windows with a margin for their shadow, such as Chromium's.
- 2026-12-17 Fullscreen of windows in tabs, stacks and splits (black before); apps can make themselves fullscreen (YouTube's
  `f`, F11). Confirmed by the developer.
- 2026-12-17 Automatic login starts ri3. Screen locking, screenshots, suspend lock in the developer's config.
- 2026-12-17 `wl-paste` and clipboard managers hung under `ri3-session`.
- 2026-12-17 A guide for AI agents on a ri3 desktop; nm-applet's icon; stricter clippy pass.
