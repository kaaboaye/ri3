# Board

Everything that was reported or planned and is not finished, so nothing gets lost between sessions. Agents: read this
first, and change it in the same commit as the work. Keep it short; details belong in docs/ or the commit. The repository
is public: nothing private in here. Newest reports go to the top of their column.

States: **now** somebody works on it · **next** in this order · **waiting** for the developer · **later** known, not
urgent. Finished things move to the end and are deleted after a while.

## Now

| what | where | notes |
| --- | --- | --- |
| Agent sessions open as ordinary windows on the workspace the user looks at, without taking the focus; no workspace 11 of their own anymore | branch of the subagent "sesje agentów" | changes decision 4 in README. Hovering must not stop the agent; a desktop size that does not depend on the tile |
| Agent sessions: `type` loses letters like `ł` in Chromium and mixes up the order of long texts with many different characters; a session's private D-Bus starts services that fight with the user's over the shared `XDG_RUNTIME_DIR` (document portal, darkman, keyring); command line tools that ask the user's desktop for approval (`op`) have to keep working in a session; `launch` always says success; no tool for i3 commands in the MCP; Chromium says it crashed after `session stop` | branch of the subagent "sesje agentów" | reported by an agent that used one |
| Finding bugs before the developer does: ri3 compared with the real i3 on random commands and windows, and long stress runs | branch of the subagent "łowca błędów" | next to it the hourly `./health` |
| Managing windows feels slower than i3: opening, moving, closing | branch `perf-latency-benchmark-vs-i3` | in final tests. Layouts wait 30 ms at most instead of 200, and not for slow apps; also cuts windows off at their tile (Chromium is at least 500 px wide and covered its neighbor); benchmark next to the real i3; `ri3-msg -t timings`. Before merging: drop the committed `tests/perf/__pycache__` |
| Portals: GlobalShortcuts (push-to-talk on a single key), Screenshot, PickColor | branch `portal-global-shortcuts-screenshot` | afterwards install the changed `contrib/ri3.portal` and `ri3-portals.conf` |

Each branch has its own worktree and subagent thread. When one is done: review, rebase onto `main`, all checks, `./update`,
tell the developer what to try, remove the worktree.

## Next

0. Agent sessions, second round (the agent that tested the MCP server took 11.7 s for five calls, nearly all of it round
   trips): a `batch` tool that runs a list of actions, stops at an error or when the user takes over, and ends with a
   screenshot; `structuredContent` with error codes; who is in control, and waiting for it; typing the output of a command
   such as `op read`, so that secrets never reach the model.
1. The small protocols of group 2 in [docs/protocols.md](docs/protocols.md): gamma-control, ext-workspace,
   security-context, xdg-dialog, system-bell, content-type, tearing, fifo, commit-timing, pointer-gestures,
   virtual-pointer, capture of single windows, alpha-modifier, pointer-warp, `wl_fixes`.
2. X11 requests i3 answers and ri3 does not: sticky, `_NET_WM_DESKTOP`, `_NET_CURRENT_DESKTOP`, `_NET_CLOSE_WINDOW`. X11
   windows that open fullscreen go to the monitor their geometry is on.
3. Color management and HDR. Needs the developer's eyes: no test shows how it looks on a real HDR monitor.
4. xdg-toplevel-drag (browser tabs dragged out as windows), portals RemoteDesktop and InputCapture, tablets,
   xdg-session-management.

## Waiting for the developer

- Do windows feel as quick as on i3, once the latency work is live?
- Log out and in once for the new `ri3-session`, see the first entry of "Done lately".
- Try on the real hardware: suspend and wake up (blocked while agents work, the app running them asks for that), the second
  monitor, sharing a window group in a call.
- One line about ri3 in the global instructions of the developer's agents? (asked, no answer yet)
- pasystray shows no icon: the distribution builds it without libappindicator. Build it with, or live without?
- The dictation tool only knows X11; the developer ports it. It can use the GlobalShortcuts portal and input-method-v2 from
  the branches above.

## Later

- The layout is saved half a second after a change, so a crash right then forgets the change. `restart.sh` fails for that
  reason now and then on a busy machine ("the same tree after a crash").
- Once in about fifteen logouts in the VM the login screen stayed black, with X running. Not explained. The scenario
  `display_manager` watches for it.
- `surface missing from known popups` in the log, a few seconds after a restart.
- `Failed to render texture …, import for wrong devices` in the log now and then: a window's contents were not drawn for a
  frame. Found by `./health` on 2026-12-17.
- `vt_switch` failed once at its first step (Mod+Return opened no terminal), not seen again in 40 runs.
- `second_gpu` failed once in the VM: the new GPU could not be read yet when it was announced.
- Chromium puts its "press Esc" hint off center when a window in tabs goes fullscreen.
- Every ri3 that starts under `ri3-session` leaves one defunct `Xwayland` child.
- Programs started after the first login complain that they cannot reach the accessibility bus: it still belongs to the X
  session before.
- X11 apps are blurry on scaled monitors. Icons of X11 windows from `_NET_WM_ICON`. Tooltips of tray icons.
- smithay can deadlock when an X11 window is unmapped; ri3 works around it. Reporting it upstream needs the developer's OK.
- Chromium cuts emoji typed by key to 16 bits; text-input (see above) may be the way around it.
- Custom modes, adaptive sync, the pointer in screenshots, dmabuf screencopy.

## Decided

- Agent sessions keep access to the user's files and to password managers that ask on the user's desktop. No private home.
- Checked fixes go live at once by `./update`.

## Done lately

- 2026-12-17 **Apps died at a restart after the monitor had been asleep** (all GTK ones, Chromium, Thunderbird), and the bar
  was missing after waking up. `ri3-session` brought the unplugged monitor back for the apps, and bars were never told that
  their monitor went. VM scenario `asleep`. Under a `ri3-session` from before this, ri3 refuses to restart then.
- 2026-12-17 The picture of what is dragged, drag and drop from and to X11 apps, Escape cancels it. Input methods
  (fcitx5 tried) and text from dictation tools: [docs/running.md](docs/running.md#input-methods-dictation-and-programs-that-type)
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
