# Board

Everything that was reported or planned and is not finished, so nothing gets lost between sessions. Agents: read this
first, and change it in the same commit as the work. Keep it short; details belong in docs/ or the commit. The repository
is public: nothing private in here. Newest reports go to the top of their column.

States: **now** somebody works on it · **next** in this order · **waiting** for the developer · **later** known, not
urgent. Finished things move to the end and are deleted after a while.

## Now

Goal of the three latency agents: no action slower than on i3, every operation, first change and finished picture.

| what | where | notes |
| --- | --- | --- |
| As quick as i3, A: from a command to the finished picture (first change 5–10 ms vs 1 ms; focus, tab, workspace finished after 17 ms vs 2–5 ms) | subagent (Opus); Astra and Gemini done | Gemini (branch perf/layout-latency-i3-parity, nothing merged yet): windows that leave the screen no longer use up a frame, windows get their frame callback and messages before ri3 draws (send away 14.8 → 7.9 ms), titles kept between frames (focus 1.1 → 0.4 ms); the same fix as Gemini on C, so merged together after Opus and recordings. The i3-like layout (RI3_IMMEDIATE_LAYOUT) gives the first change at once, but with vsync costs the finished picture one refresh, and growing windows look bad: not the default; it comes back with tearing |
| As quick as i3, B: opening windows (GTK terminal 54 ms vs 22 ms) | subagent (Opus); Astra and Gemini done | ri3's own share is 0.09 ms; exec without a shell is live (1.5–2.5 ms). The rest is the apps on Wayland: GTK 3 loads the cursor theme itself (5–7 ms) and waits a fixed 16 ms after its first configure, foot spends 4.4 ms on the keymap. The benchmark gives i3 8.5 ms with GTK (no XSETTINGS on its Xvfb). Waiting for a recording: new windows learn their monitor before their first frame (branch perf/faster-window-open-latency) |
| As quick as i3, C: real monitors and keyboard (key press to picture, vblank, udev), a fair comparison with i3 | subagent (Opus); Gemini done | Gemini (branch perf-udev-vblank-input-latency, rebased, with a fix so tearing is not held back by pacing): ri3 knows the vblank phase also when idle and draws just before it (a key after a mouse move 28.8 → 12.4 ms; 144 Hz pacing worked never before), windows get their frame callbacks before ri3 draws (focus and workspace in one refresh, 27 → 12.5 ms), each monitor redraws on its own (typing next to an animation on the other one 17 → 11 ms). Merged after a recording. On a 60 Hz monitor i3 without a compositor is half a refresh ahead in the middle of the screen; tearing covers that |
| Finding bugs before the developer does: ri3 compared with the real i3 on random commands and windows, and long stress runs | branch of the subagent "łowca błędów" | next to it the hourly `./health` |

Also running: a recorder that keeps
every frame ri3 draws and finds flashes, flicker and half-drawn frames (Sonnet): nothing about speed is merged before
its recording was looked at. Rule for all of them: what only makes the headless benchmark quicker does not count. The measure is
a real monitor, against i3 on Xorg without a compositor (the developer had no picom): it draws into the buffer on the
monitor at once, never waits for vblank and tears, so a tear-free ri3 loses about half a refresh on average (8 ms at 60 Hz).

Each branch has its own worktree and subagent thread. When one is done: review, rebase onto `main`, all checks, `./update`,
tell the developer what to try, remove the worktree.

## Next

1. Color management and HDR. Needs the developer's eyes: no test shows how it looks on a real HDR monitor.
2. xdg-toplevel-drag (browser tabs dragged out as windows), portals RemoteDesktop and InputCapture, tablets,
   xdg-session-management.

## Waiting for the developer

- Do windows feel as quick as on i3, once the latency work is live?
- Try on the real hardware: suspend and wake up (blocked while agents work, the app running them asks for that), the second
  monitor, sharing a window group in a call.
- One line about ri3 in the global instructions of the developer's agents? (asked, no answer yet)
- pasystray shows no icon: the distribution builds it without libappindicator. Build it with, or live without?

## Later

- The layout is saved half a second after a change, so a crash right then forgets the change. `restart.sh` fails for that
  reason now and then on a busy machine ("the same tree after a crash").
- Once in about fifteen logouts in the VM the login screen stayed black, with X running. Not explained. The scenario
  `display_manager` watches for it.
- `surface missing from known popups` in the log, now and then in everyday work (Thunderbird, Chromium): most likely
  an app asks for a grab for a menu and destroys it before its next commit; smithay keeps the asked grab and only logs.
  Harmless; smithay could forget the grab when the popup goes (`wayland/shell/xdg/mod.rs`). Found by `./health`.
- `Failed to render texture …, import for wrong devices` in the log now and then: a window's contents were not drawn for a
  frame. Found by `./health` on 2026-12-17.
- `vt_switch` failed once at its first step (Mod+Return opened no terminal), not seen again in 40 runs.
- The udev backend waits for the GPU itself where the kernel cannot (`element.sync.wait()` in `backend/udev.rs`); seat
  access through libseat is synchronous, in ri3-session and in the udev backend.
- Slower than i3 still: the first reaction (5 to 10 ms, i3 1 ms), opening a GTK terminal (54 ms, i3 22 ms), the finished
  picture after a change of focus, tab or workspace (17 ms, i3 2 to 5 ms).
- After a restart three windows (Chromium, Thunderbird, xfce4-terminal) were taken for new ones and lost their places,
  once, on the real desktop, under the ri3-session from before the login fixes; not seen in the VM with the same programs.
  Places now wait 5 s for late windows, and the log says which window came back, which is late and which was not recognized.
- A restart sometimes holds the old picture for a whole second instead of 50 ms (`the desktop is back on the monitors
  after=1.02s`): something did not have its contents in time.
- `second_gpu` failed once in the VM: the new GPU could not be read yet when it was announced.
- e2e `fences` ("a new layout waits again") fails now and then on a busy machine: after a long hold the window counts
  as slow and the next layout no longer waits for it. Passes alone.
- `restart` in the VM failed once at "and can be unlocked" (after a crash while locked), and `restart_input` let go of
  Shift one letter early, both with four test runs side by side on 2026-12-18; both pass alone.
- Chromium puts its "press Esc" hint off center when a window in tabs goes fullscreen.
- Every ri3 that starts under `ri3-session` leaves one defunct `Xwayland` child.
- X11 dock windows (`_NET_WM_STRUT_PARTIAL`) and `_NET_WM_VISIBLE_NAME` are not handled.
- Programs started after the first login complain that they cannot reach the accessibility bus: it still belongs to the X
  session before.
- X11 apps are blurry on scaled monitors. Icons of X11 windows from `_NET_WM_ICON`. Tooltips of tray icons.
- Nothing is sent to smithay (no issue, PR or comment) until the developer says so, and only after the README and docs
  were cleaned up. Then: the two fixes of the fork (docs/smithay.md), and asking for ri3 in smithay's list of
  compositors as "i3-compatible tiling Wayland compositor with built-in computer use for AI agents".
- Windows that have not redrawn at their new size yet are drawn with their last column and row of pixels stretched: in
  foot that is streaks of digits, in xfce4-terminal its scroll bar over half the monitor. Seen after the 30 ms of a
  transaction (Chromium) and in the i3-like layout. Fill with the window's background color instead.
- `a second screen locker was refused: the session is already locked` in the log: swayidle starts swaylock again while
  the screen is locked (its timeout or before-sleep); ri3 refuses the second one and the first stays. Harmless.
- A window an app hides by attaching an empty buffer comes back after a restart as an empty managed window
  (ri3-session never resets `committed`). Rare: GTK, Qt and Chromium destroy their hidden windows.
- In the VM's `restart` scenario "crash: the picture is the same" failed once with tests running side by side;
  passes alone.
- Chromium cuts emoji typed by key to 16 bits; text-input (see above) may be the way around it.
- Custom modes, adaptive sync, the pointer in screenshots, dmabuf screencopy.

## Decided

- 2026-12-18 Speed against i3 without a compositor (the developer's i3): single changes (a key, a command, a click after
  a quiet moment) go to the monitor without waiting for vblank, tearing once like on i3; anything that keeps changing
  (video, scrolling, animations, dragging) stays in step with the monitor. Default on, can be switched off. Whether the
  new layout shows before the windows have redrawn is decided on recordings of both.
- The dictation tool (ttser) is ported by its own agent; ri3 offers it the GlobalShortcuts portal and input-method-v2.
- Agent sessions keep access to the user's files and to password managers that ask on the user's desktop. No private home.
- Checked fixes go live at once by `./update`.

## Done lately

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
