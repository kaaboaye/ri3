# Running ri3 on real hardware

ri3 can run as your session from a text console (VT) or a display manager. It then drives the monitors itself
(DRM/KMS), reads keyboard, mouse and touchpad through libinput, and gets access to them through a seat session
(systemd-logind or seatd), like sway does. This backend is `--backend udev`; it is picked automatically when ri3
starts on a VT and neither `WAYLAND_DISPLAY` nor `DISPLAY` is set.

Coming from i3? [Moving from i3](moving-from-i3.md) has what to change and an example config.

## Before the first try

1. **Build** in the dev container: `./dev cargo build` gives `target/debug/ri3` (our crates unoptimized, the heavy
   dependencies optimized; fine for trying). `./dev cargo build --release` gives a smoother `target/release/ri3`.
2. **Host libraries.** The binary is built in the Arch container and runs on the host, so the host needs the
   same shared libraries. Check with `ldd target/debug/ri3 | grep 'not found'`. The one that is
   usually missing is `libseat.so.1`, from the `seatd` package (`sudo pacman -S seatd`). Installing it is enough: libseat
   talks to systemd-logind, the seatd service does not need to run. X11 programs need `xorg-xwayland`, and
   `foot`, `swaylock` and `swayidle` are good to have (see below).
3. **A way out.** Ctrl+Alt+BackSpace always quits ri3 on real hardware. i3's default exit binding
   (`$mod+Shift+e`, which asks first) works too, and `ri3-msg exit`.
4. **A terminal** on `$mod+Return`. Wayland terminals (foot, alacritty, kitty, wezterm) and GTK ones work natively;
   X11-only programs (xterm, urxvt, feh, …) run through Xwayland, which ri3 starts itself (`--no-xwayland` turns it
   off).
5. **The config.** `target/debug/ri3 -C` checks the one ri3 would use and lists what in it only works on X11.

## Trying it from a text console

1. Switch to a free VT with Ctrl+Alt+F3 and log in. (Your X session stays where it is; with LightDM that is VT7,
   Ctrl+Alt+F7. `loginctl show-session $XDG_SESSION_ID -p VTNr` in a terminal of that session tells.)
2. Start ri3 with a log file, and your keyboard layout if it is not US:

       cd ~/code/ri3
       target/debug/ri3-session 2>/tmp/ri3.log

   ri3 logs `ri3 is running` with the Wayland socket and the IPC socket, one `enabled` line per monitor, and
   exits with an error (giving the console back) if it cannot open the seat, the GPU or any monitor. The keyboard
   layout comes from `input` lines in the config (see [Keyboard, mouse and touchpad](#keyboard-mouse-and-touchpad));
   without them, `XKB_DEFAULT_LAYOUT=pl` in front of the command does the same.
   Programs that keep one instance per user (xfce4-terminal, Chromium, Thunderbird) open their windows in the
   session they already run in. While X is still running, start a terminal that does not (foot, `xfce4-terminal
   --disable-server`) or log out of X first.
3. What to expect: the monitors switch mode (they go black for a moment), then you see an empty black desktop
   with a mouse pointer and your `bar {}` blocks drawn by `ri3-bar` (it has to sit next to the `ri3` binary or
   be on `PATH`). Your config's `exec` lines run and your bindings work: `$mod+Return`
   opens a terminal, windows tile like in i3. Titlebars, borders, workspaces, IPC (`ri3-msg`, i3ipc scripts) work
   as in the nested window.
4. Back to X: Ctrl+Alt+F7 (or wherever your X session is). ri3 keeps running in the background (paused, it does
   not draw); Ctrl+Alt+F3 returns to it.
5. Quit with Ctrl+Alt+BackSpace or `ri3-msg exit` from a terminal inside it. You are back at the shell prompt.

If ri3 hangs, VT switching stops working too (ri3 itself asks for the switch). Then log in from another machine
(`ssh`) and run `pkill ri3`, or `pkill -9 ri3`: logind gives the console back when ri3 dies, even when it is killed.

## Logs

- ri3 logs to stderr; redirect it (`2>/tmp/ri3.log`) when starting from a console, since the screen is taken
  over. More detail: `RUST_LOG=debug`, or targeted, e.g. `RUST_LOG=info,ri3=debug,smithay::backend::drm=debug`.
- Started from a display manager, stderr ends up in the display manager's session log: with LightDM
  `~/.xsession-errors`, with SDDM `~/.local/share/sddm/wayland-session.log`, with GDM the user journal
  (`journalctl --user -b`).
- Useful lines: `starting on real hardware` (seat and GPU), `GPU added`, `monitor connected` (with the
  `make model serial` identifier for `output` lines), `enabled` (mode in use), `session paused` / `resumed` (VT
  switches).

## From a display manager

Once, after trying it: put the programs into `dist/` and add ri3 to the sessions LightDM, SDDM or GDM offer at login.

    ./update
    sed "s|^Exec=.*|Exec=${PWD}/dist/ri3-session --backend udev|" contrib/ri3.desktop |
        sudo tee /usr/share/wayland-sessions/ri3.desktop

## Updating and restarting while you work

`ri3-session` starts ri3 and keeps the apps when ri3 restarts. Start it instead of `ri3`, with the same options.

- `./update` builds the current source, replaces the programs in `dist/` and restarts the running ri3 into the new
  version. The picture stands still for a moment (a tenth of a second in the test VM), then everything goes on where
  it was: windows, tabs, focus, marks, scratchpad, floating windows, pointer, binding mode, clipboard, bars, agent
  sessions. What you type meanwhile is not lost. While a key or mouse button is down ri3 waits with it, for at most
  two seconds.
- The `restart` command (`$mod+Shift+r` in i3's default config, or `ri3-msg restart`) does the same without building.
- If the new version does not start, the running one goes on and says so. If ri3 crashes, it is started again, which takes
  a moment longer; the last picture stays meanwhile. After several crashes in a minute it starts without the old layout,
  then in the last version that worked. If nothing helps, the session ends and the console or login screen is back.
- If ri3 stops answering for 10 seconds, ri3-session ends it and starts it again in the same way, and says so. If
  Xwayland does not answer either, it is ended too: X11 apps lose their windows, and the next one starts a new Xwayland.
  ri3 itself ends an Xwayland that it has waited for for 3 seconds, so that the rest of the desktop goes on.
- A locked screen stays locked. Monitors that are off stay off. On another virtual terminal, the restart waits until you
  are back.

What you may notice: open menus and drags end, and so do screen shares (the app has to ask again). `exec_always`
commands run again, `exec` ones do not, like in i3. Bars go on as they are, unless their config or `ri3-bar` itself
changed; another program as `i3bar_command` starts again.

The monitors keep their signal if the new ri3 would set them up the same way. If not, because their `output` lines in the
config changed, they are black for one to two seconds. The log tells which it was: `the monitors go on as they are`, or
`setting up the monitors from scratch` with the reason. `the desktop is back on the monitors` is the end of the restart.

`ri3-session` itself is only replaced at the next login. If it is from before it could do this, the console shows for a
moment instead of the last picture, and what is typed meanwhile is lost.

Without `ri3-session` (`ri3` started directly) `restart` only reloads the config.

## Session environment

Programs started by ri3 (`exec`, bindings, `ri3-msg exec`) get `WAYLAND_DISPLAY`, `I3SOCK`,
`XDG_SESSION_TYPE=wayland`, `XDG_CURRENT_DESKTOP=ri3` and Xwayland's `DISPLAY`. On real hardware ri3 also hands them
to D-Bus and systemd, for programs those start later (portals, notification daemons). These are shared by all sessions
of a user: while ri3 runs next to an X session, they open their windows in ri3. ri3 puts the old values back when it
exits; after a crash, run `dbus-update-activation-environment --systemd DISPLAY XAUTHORITY XDG_CURRENT_DESKTOP` and
`systemctl --user unset-environment WAYLAND_DISPLAY` in the X session.

`RI3_DOCS` is the path of [a guide for AI agents](for-agents.md) that look around on the desktop they run on:
`$XDG_RUNTIME_DIR/ri3/AGENTS.md`, written by ri3 when it starts. `ri3-msg -t get_version`, the `--help` of ri3's programs
and `ri3 --guide` lead to it too.

`i3-msg`, `i3-nagbar`, `i3-sensible-terminal` and the like lead to ri3's versions in programs ri3 starts: a directory
with these names comes first in their `PATH`.

Other knobs, read when ri3 starts:

| variable | effect |
| --- | --- |
| `XKB_DEFAULT_LAYOUT`, `XKB_DEFAULT_VARIANT`, `XKB_DEFAULT_OPTIONS` | keyboard layout where no `input` line sets one |
| `XCURSOR_THEME`, `XCURSOR_SIZE` | pointer theme and size (default `default`, 24) |
| `RI3_DRM_DEVICE` | render with this GPU, e.g. `/dev/dri/card1`, instead of the boot GPU |
| `RI3_PLANES` | what the display controller may show by itself: `default` the pointer and fullscreen windows, `none` nothing (try it when the picture flickers or the pointer misbehaves), `overlays` other windows too (saves power, can drop frames) |
| `RI3_LATE_FRAMES` | `0` draws each frame right after the previous one is on the monitor, not as late as possible. Try it when videos or animations stutter; everything else answers a little later then |
| `RUST_LOG` | log level |

Current versions of Chromium, Electron, Firefox, GTK and Qt run as Wayland clients by themselves (see
[apps](moving-from-i3.md#apps)). GPU clients hand their buffers over through linux-dmabuf.

## Monitors

Without configuration every monitor uses its preferred mode at scale 1, placed left to right in the order they
were found. The `output` directive (sway's syntax, a ri3 extension) changes that; lines for the same output add up
and are applied at startup, on `reload` and whenever a monitor is plugged in:

    output <name> [mode <width>x<height>[@<rate>Hz]] [position <x> <y>] [scale <factor>]
                  [transform normal|90|180|270|flipped|flipped-90|flipped-180|flipped-270] [enable|disable]

`<name>` is the connector (`DP-1`, `HDMI-A-1`, `eDP-1`; `ls /sys/class/drm` lists them, and the names X11 drivers use,
like `DisplayPort-0`, [work too](moving-from-i3.md#how-ri3-reads-an-i3-config)), the monitor's `"make model serial"` as
logged at `monitor connected` (it follows the monitor to another port), or `*` for all. Positions and sizes are in
logical pixels, so a 3840x2160 monitor at scale 1.5 is 2560x1440 large. Rotations are clockwise. Without a rate a mode
runs at the monitor's preferred one, often 60 Hz. The setup this was written for:

    # 1440p on the left, 4K at 1.5 on its right
    output DP-1 mode 2560x1440@144Hz position 0 0
    output DP-3 mode 3840x2160@60Hz scale 1.5 position 2560 0

Leaving out the positions places them the same way automatically. Clients that support
`wp-fractional-scale-v1` (GTK 4, Qt 6, Chromium, Firefox, foot, …) draw sharply at 1.5; others draw at 2 and are
scaled down. Titlebars are drawn at the monitor's resolution.

A monitor that is unplugged, or disconnects when it is switched off or falls asleep (many DisplayPort ones do), gives
its workspaces to another one and gets them back when it returns.

`wlr-randr` and `kanshi` work through wlr-output-management; what they change lasts until the next `reload`.

## Keyboard, mouse and touchpad

i3 leaves input devices to X (`setxkbmap`, `xset r rate`, `xinput`, `/etc/X11/xorg.conf.d`); ri3 configures them
itself with sway's `input` directive. i3 would reject it, so to share one config keep the ri3-only lines in
`~/.config/ri3/config` (read instead of the i3 one) next to `include ~/.config/i3/config`. To give a key another
binding than the i3 config does, put it above the `include`: of two bindings for a key the first one counts.

    # setxkbmap pl -option caps:escape; xset r rate 250 40
    input type:keyboard {
        xkb_layout pl
        xkb_options caps:escape
        repeat_delay 250
        repeat_rate 40
    }
    input type:touchpad {
        tap enabled
        natural_scroll enabled
        dwt enabled
    }
    input type:pointer accel_profile flat

The identifier is `*`, a type (`type:keyboard`, `type:pointer`, `type:touchpad`, `type:touch`, `type:tablet_tool`,
`type:switch`) or one device as `vendor:product:name`, which ri3 logs at `input device` when the device appears (like
`swaymsg -t get_inputs` shows it). The most specific line wins. Options: `xkb_layout`, `xkb_variant`, `xkb_options`,
`xkb_model`, `xkb_rules`, `xkb_numlock` and `xkb_capslock` (whether they are on at the start), `repeat_delay` (ms),
`repeat_rate` (per second), `natural_scroll`, `tap`, `tap_button_map lrm|lmr`, `accel_profile flat|adaptive`,
`pointer_accel -1..1`, `left_handed`, `middle_emulation`, `dwt`, `scroll_method two_finger|edge|on_button_down|none`,
`scroll_factor`, `click_method button_areas|clickfinger`; on/off options take `enabled`/`disabled`. They apply at
startup, on `reload` and when a device is plugged in. A keyboard with its own `xkb_*` lines switches the layout while
it is typed on. Agent sessions always use the layout of the keyboard you type with.

The mouse works like in i3: clicking a titlebar or tab focuses it, scrolling on tabs switches tabs, `floating_modifier`
plus left drag moves floating windows and plus right drag resizes them (tiling ones too, at the nearest border),
dragging borders resizes, `tiling_drag` moves tiled windows by their titlebar or with the modifier (hold
`tiling_drag swap_modifier` to swap instead), `bindsym button1..9` with `--whole-window`, `--border`,
`--exclude-titlebar` and `--release` run on the clicked window, and `focus_follows_mouse` and `mouse_warping` behave
as in i3. A key press during a drag cancels it; what an app drags (a file, a link) only Escape cancels, so bindings can
switch the workspace on the way. Games and 3D apps can lock or confine the pointer.

## Remote desktops and virtual machines

An app that shows another desktop needs all keys, also those of ri3's bindings. Remmina, virt-manager and others ask for
them (`keyboard-shortcuts-inhibit` on Wayland, a keyboard grab on X11) and get them while their window has the focus.

**The way out is Super+Escape.** It gives ri3 its keys back; pressed again, the app has them. It works without any
configuration and whatever `$mod` is, unless you have your own `--inhibited` binding for it. The mouse is another way:
once another window has the focus, ri3's keys are back.

    # Works while an app has all keys (sway's syntax)
    bindsym --inhibited $mod+Shift+q kill
    # Never for these windows; `shortcuts_inhibitor enable` allows it again
    for_window [class="^chromium$"] shortcuts_inhibitor disable

`ri3-msg shortcuts_inhibitor disable` does the same for the focused window, or with criteria for others. A decision
stays with the window, also over a restart of ri3. Ctrl+Alt+F1 to F12 and Ctrl+Alt+Backspace always work, and the lock
screen gets its keys whatever an app asked for. Mouse bindings and `floating_modifier` are not affected.

## Locking, idle and monitor power

i3 setups lock with `xss-lock`/`i3lock` and blank the screen with `xset dpms`; on Wayland the compositor provides
the hooks and swayidle/swaylock use them (`pacman -S swaylock swayidle`). Monitors are turned off with sway's
command `output <name|*> power off|on|toggle` (a ri3 extension) or any wlr-output-power-management tool (`wlopm`);
when all are off, a key press or the mouse turns them on again, as X does. [Moving from i3](moving-from-i3.md) has the
config lines: locking after a while, before suspending and on `loginctl lock-session`. Windows that play video (mpv,
Firefox, Chromium) inhibit idle while they are visible and the session is not locked.

While the session is locked nothing but the lock screen is drawn (screenshots and screen recorders see it too), keys
and clicks only reach the locker, and no binding runs (Ctrl+Alt+BackSpace does not quit; VT switching works). If the
locker crashes the session stays locked and black; start a new one, e.g. from another VT or over ssh:
`I3SOCK=$(ls $XDG_RUNTIME_DIR/ri3/ipc-socket.*) ri3-msg exec swaylock`.

## Screenshots, recording and the clipboard

`grim` (whole screen, `grim -o DP-1`, or a region with `grim -g "$(slurp)"`) and screen recorders like `wf-recorder`
work through wlr-screencopy and ext-image-copy-capture. The pointer is not included. Clipboard tools work without a
focused window: `wl-copy`/`wl-paste` (also `--primary`), clipboard managers (`cliphist`, `clipman`, `wl-paste
--watch`). X11 apps share the clipboard and the primary selection with Wayland apps. `primary_selection disabled` in
the config (sway's syntax) turns the latter off, so a middle click pastes nothing: like in sway, apps do not get the
protocol for it (after a `reload`, apps started from then on), and X11 apps do not get what Wayland apps select. Selecting
text and copying it with Ctrl+C or Ctrl+Shift+C works as always. Agent
sessions are separate displays: nothing in them can capture your screen or read your clipboard.

    # maim | xclip -selection clipboard -t image/png, and maim -s for a region
    # Escape while choosing the region leaves the clipboard as it was.
    bindsym Print exec grim - | wl-copy -t image/png
    bindsym $mod+Shift+s exec region=$(slurp) && grim -g "$region" - | wl-copy -t image/png

## Input methods, dictation and programs that type

fcitx5 works by itself once it runs (`exec --no-startup-id fcitx5`): it connects as an input method
(`input-method-v2`) and apps tell it about their text fields (`text-input-v3`). Do not set `GTK_IM_MODULE` or
`QT_IM_MODULE` for Wayland apps. Its candidates show at the text cursor in foot, GTK and Chromium; older Chromium and
Electron versions need `--enable-wayland-ime`. ibus should work the same way but has not been tried, and X11 apps need
their own way (XIM), as on any X server. ri3's key bindings come before an input method, and behind the lock screen it
gets neither keys nor text fields.

A program that inserts text, like a dictation tool, has two ways:

| | input method (`zwp_input_method_v2`) | virtual keyboard (`zwp_virtual_keyboard_v1`, what `wtype` uses) |
| --- | --- | --- |
| how | commits text, up to 4000 bytes at once, any characters | presses keys of a keymap it brings along |
| where | in text fields of apps that know `text-input-v3`: foot, GTK, Chromium; Qt has not been tried | in every window, also X11 ones (there the first characters of an unusual keymap can come out wrong) |
| besides | shows text that is not final yet (preedit), sees what is around the cursor, knows password fields | key combinations, Enter, pasting with Ctrl+V |
| limits | only one can be connected: while fcitx5 runs, others are told `unavailable` | key bindings see its keys; the user's keyboard layout changes while it types |

So try the first way and fall back to the second:

1. Get a `zwp_input_method_v2` for the seat. `unavailable`: there is another one, use the virtual keyboard.
2. Wait for `activate` and `done`, half a second at most. Nothing comes if the focused window has no text field, is an
   X11 window or an agent session: use the virtual keyboard.
3. `commit_string`, then `commit` with the number of `done` events so far. Text for a field the user has left meanwhile
   is dropped.
4. Disconnect once the text is in, so that other input methods can connect. While connected, `set_preedit_string` shows
   what may still change.

[`input_method_client.rs`](../crates/ri3-bar/examples/input_method_client.rs) does that in `type TEXT`. Two things to
know: foot drops text that arrives at the very moment it reports a moving cursor (under output that moves the cursor a
thousand times a second, 4 to 9 of 200 insertions were lost), and Chromium reports a field that has the focus as a page
opens only once it is clicked or its window gets the focus again.

Agent sessions have neither of the two: what happens in them goes through the agent's actions.

## Launchers, window switchers and taskbars

rofi (2.0 and later), fuzzel and wofi open as layer-shell surfaces with the keyboard. `rofi -show window` and taskbars
like waybar's get the list of windows through wlr-foreign-toplevel-management (and ext-foreign-toplevel-list): they can
focus, close and fullscreen windows; a window in the scratchpad counts as minimized, and minimizing one puts it there.
An agent session is one window in that list; what is open inside it does not show up.

## Agent sessions

A session is a window with the app id `ri3-agent` and its name in the title: `upload-invoices (agent)`, or
`upload-invoices (you are in control)` after you clicked, typed or scrolled in it. It opens on the workspace you are on,
without the focus. To have them all somewhere else, or one of them:

    assign [class="^ri3-agent$"] 11: agents
    for_window [class="^ri3-agent$" title="^upload"] floating enable

Closing the window ends the session and the apps in it. Browser profiles stay, in `~/.local/state/ri3/sessions/NAME`.

What a session has of its own and what it shares with you:

| | |
| --- | --- |
| home directory, network | yours |
| environment | yours, except for what leads to your display, buses and ri3 |
| sound, 1Password (`op`), ssh-agent, gpg-agent and other services with a socket | yours: everything in your `$XDG_RUNTIME_DIR` is linked into the session's, except for what belongs to your desktop itself (below). What appears later is linked when it appears, so 1Password may start after the session |
| display, clipboard, keyboard focus, pointer | its own |
| light or dark, accent color, fonts | yours, also when you change them: the session's portal asks yours |
| D-Bus session bus | its own. It only starts the desktop portal (`xdg-desktop-portal-gtk`, for file choosers) and the accessibility bus |
| `systemctl --user`, notifications, GNOME's virtual file systems, dconf | none. Settings can be read, not changed |
| passwords in the keyring | none. Chromium keeps the session's profile without one |
| recently used files in file choosers | its own |

Directories in the session's `$XDG_RUNTIME_DIR` (`$XDG_RUNTIME_DIR/ri3/session-NAME`) are its own, and the sockets and
files in them are links. So a daemon that is started a second time in the session replaces a link, not your socket. Not
linked are your buses, Wayland sockets, systemd, dconf, the mounts of the document portal and gvfs, and the sockets
through which VS Code and qutebrowser would open their windows on your desktop instead of in the session.

Sessions need `dbus-daemon` (package dbus).

## Errors

Problems in the config show in a red bar at the top, at startup and after a `reload`, with buttons to edit the file
and to read what is wrong (also in the log). The bar is `ri3-nagbar`, which takes i3-nagbar's options and swaynag's
`-e bottom`.

## Tray

The bar shows the icons of programs that speak StatusNotifierItem, the D-Bus protocol that replaced X11 tray icons
(KDE, Qt, Electron and libappindicator programs use it). `tray_output` and `tray_padding` work as in i3: without
them the tray is on the bar's first output, `tray_output none` turns it off. A left click activates the program (or
opens its menu, if that is all it has), a right click opens the menu, middle clicks and scrolling go to the
program. Icons come from the GTK icon theme (`gtk-icon-theme-name` in `~/.config/gtk-3.0/settings.ini`).

The bar also provides the registry programs look for (`org.kde.StatusNotifierWatcher`), so nothing else has to run.
Programs can start before or after it. X11 tray icons (what `i3bar` shows) do not work: there is no XEmbed tray.

| program | on ri3 |
| --- | --- |
| nm-applet | `exec nm-applet`: ri3 adds the `--indicator` it needs, without which it only tries an X11 icon |
| blueman-applet | `exec blueman-applet`, nothing to set up |
| pasystray | only if built with libappindicator (its `configure` enables that when the library is there). Arch's and Manjaro's package is not and would crash as a Wayland client, so ri3 does not start it then. Rebuild the package with `libappindicator-gtk3` installed, or bind the volume keys to `wpctl`/`pactl` and use `pavucontrol` |

An icon that does not appear: `busctl --user get-property org.kde.StatusNotifierWatcher /StatusNotifierWatcher
org.kde.StatusNotifierWatcher RegisteredStatusNotifierItems` lists what has registered. Programs may hide their icon
(status `Passive`), as nm-applet does without NetworkManager and blueman without a Bluetooth adapter.

## Desktop portals

Apps ask for some things through xdg-desktop-portal, sandboxed ones for everything. ri3 itself does what needs the
compositor: [sharing the screen](#screen-sharing), [screenshots](#screenshots-for-apps) and
[keys that work everywhere](#shortcuts-of-apps). GTK's portal does the rest (file chooser, settings, …).

Setup, once, and again when one of these files changed (PipeWire, WirePlumber, `xdg-desktop-portal` and
`xdg-desktop-portal-gtk` have to be installed):

    sudo install -m644 contrib/ri3.portal /usr/share/xdg-desktop-portal/portals/ri3.portal
    install -Dm644 contrib/ri3-portals.conf ~/.config/xdg-desktop-portal/ri3-portals.conf
    systemctl --user try-restart xdg-desktop-portal

and in `~/.config/ri3/config`, so a portal service left over from another session (i3, for example) notices ri3:

    exec systemctl --user try-restart xdg-desktop-portal

If an app gets no answer, check that ri3 logged `desktop portals on the session bus`, and what
`journalctl --user -u xdg-desktop-portal -b` says.

## Screen sharing

Chromium, Firefox, OBS and others can share a monitor, a window or a *group*: any container, such as one tabbed half of
the screen, or a whole workspace.

When an app asks to share (in Chromium: the *Window* tab of its dialog offers windows and groups, *Entire screen*
monitors), ri3 dims the screen, outlines what can be shared and lists it, hidden workspaces included. Groups are
named like in i3, `T[firefox foot]`. Press the key shown or click; arrows and Enter work too, Escape cancels. The
group around the focused window is preselected.

A shared group is followed live. The stream shows the windows the container shows, without tabs, titlebars and
borders (so nobody reads the titles of your other tabs): switching tabs switches the picture, windows moved in or
out appear or disappear, and it keeps going on a hidden workspace. To add a window to a tabbed group, focus it and
`move left`/`right` into the group, or mark the group once and use `move container to mark share`. Closing the
group's last window ends the stream. While the screen is locked, viewers keep seeing the last picture, and nothing
new can be shared.

On a GPU the frames never leave it: ri3 draws them into buffers the app reads directly (Chromium does), so sharing
costs little CPU. Apps that cannot do that get them through shared memory.

`ri3-msg -t screencast` prints running casts and the open picker. `ri3-msg -t screencast '{"action":"pick","hint":"c"}'`
(or `"con_id":12`, `"output":"DP-1"`) chooses, `{"action":"cancel"}` closes the picker, `{"action":"stop","cast":1}`
ends a cast.

## Screenshots for apps

Apps and Flatpaks take screenshots and pick colors through the Screenshot portal. (`grim` and the like do not need it, see
[above](#screenshots-recording-and-the-clipboard).)

- An app that wants the whole screen at once: the portal asks once whether it may, and remembers the answer.
  `flatpak permission-reset APP_ID` takes it back; `flatpak permissions screenshot` lists who may.
- An app that lets you choose: the same picker as for sharing, with all monitors together as the first choice. Dragging
  over the screen takes an area.
- A color: a magnifying glass follows the pointer. Click or press Enter; arrows move by one pixel.

Nothing of this is in the picture. Pictures have the pixels of the monitor, whatever its scale; one over several monitors
has those of the sharpest, and the others are enlarged to match. Behind the lock screen no app gets anything. The files are
in `$XDG_RUNTIME_DIR/ri3/screenshots`, in memory and readable by you only; ri3 keeps the last ten.

GTK 3 and 4 programs (Firefox among them) show the button that picks a color from the screen if they run as a Flatpak, or
with `GTK_USE_PORTAL=1` in their environment.

`ri3-msg -t screenshot` prints what an app asks for, and answers for tests and scripts, like `-t screencast`:
`{"action":"pick","output":"DP-1"}` (`"*"` for all monitors), `"con_id":12`, `"area":[X,Y,WIDTH,HEIGHT]` or, for a color,
`"point":[X,Y]`; `{"action":"cancel"}`.

## Shortcuts of apps

Apps can have keys that work in every window: push-to-talk, dictation, media keys. They register them with the
GlobalShortcuts portal and hear of the press and of the release. Two ways to give them keys:

- The app proposes some and ri3 asks once. The list on the screen shows what each shortcut does: Enter allows them, Space
  changes the keys of the selected one, Delete takes them away, Escape is no, N is never. ri3 remembers it in
  `~/.local/state/ri3/shortcuts.json`.
- A line in the config, for which nothing is asked. Any key will do, also one without modifiers, or a mouse button:

      # global APP_ID SHORTCUT_ID
      bindsym Scroll_Lock global org.example.Dictation push-to-talk
      bindsym --whole-window button8 global org.example.Dictation push-to-talk

The app's key is held as long as yours is, whatever happens to focus, workspace, binding mode or config meanwhile. Windows
do not see it. Locking the screen, switching to another VT and restarting ri3 let go of it. Your own bindings win over keys
an app proposed (keys in the config work in their binding mode only, agreed ones in all). Remote desktops and virtual
machines that get all keys get these too, except for lines with `bindsym --inhibited`. Behind the lock screen there are
no shortcuts, and no questions. While the app does not run, the key is an ordinary one. A restart of ri3 goes unnoticed by
the app.

    ri3-msg -t shortcuts                   # which apps have what, and the ids for the config
    ri3-msg -t shortcuts '{"action":"configure","app_id":"org.example.Dictation"}'      # the list on the screen
    ri3-msg -t shortcuts '{"action":"bind","app_id":"org.example.Dictation","shortcut":"push-to-talk","trigger":"CTRL+F9"}'
    ri3-msg -t shortcuts '{"action":"forget","app_id":"org.example.Dictation"}'         # revoke; it has to ask again

Chromium's extensions (commands set to *Global* in `chrome://extensions/shortcuts`) and Electron apps (`globalShortcut`)
work like this by themselves. They only use the press.

xdg-desktop-portal gives shortcuts only to apps it can name. A Flatpak has a name. Any other program tells its own (the
first D-Bus call below), and a file `NAME.desktop` has to exist in `/usr/share/applications` or
`~/.local/share/applications`. Arch's Chromium calls itself `org.chromium.Chromium` but comes with `chromium.desktop`, so
its extensions need one more file:

    printf '[Desktop Entry]\nType=Application\nName=Chromium\nExec=chromium\nNoDisplay=true\n' \
        >~/.local/share/applications/org.chromium.Chromium.desktop

A program of your own does this on the session bus, with `org.freedesktop.portal.Desktop` at
`/org/freedesktop/portal/desktop` (`crates/ri3/examples/shortcuts_client.rs` is complete):

    org.freedesktop.host.portal.Registry.Register("org.example.Dictation", {})
    org.freedesktop.portal.GlobalShortcuts.CreateSession({handle_token: "a", session_handle_token: "b"})
        → Response signal of the request: {session_handle: S}
    org.freedesktop.portal.GlobalShortcuts.BindShortcuts(S, [("push-to-talk",
        {description: "Talk while held", preferred_trigger: "Scroll_Lock"})], "", {handle_token: "c"})
        → Response once the user agreed, at once if they did before: 0 and {shortcuts: …}, or 1 for no
    signal Activated(S, "push-to-talk", milliseconds, {activation_token: …})
    signal Deactivated(S, "push-to-talk", milliseconds, {})

If the session's `Closed` signal comes (ri3 exits) or `org.freedesktop.portal.Desktop` gets a new owner (the portal service
was restarted), start over.

## When something feels slow

`ri3-msg -t timings | jq -c '.[]'` lists the last changes of the layout, the newest at the end, with what each waited
for. Times are milliseconds from the cause:

    {"cause":"resize set width 70 ppt","ago":4236.0,"asked":0.1,"windows":[{"window":"t3code#1","drew":61.0},
     {"window":"foot#2","drew":7.0}],"shown":7.1,"presented":14.9}

`windows` had to draw a new size and did so after `drew`; the new layout was ready at `shown` and on the monitor at
`presented`. ri3 did not wait for a window that drew later than `shown`: it was slow the last time, or took longer than
30 ms. ri3 always keeps this list, it costs nothing. `tests/perf/README.md` is about comparing ri3 with i3.

## What is tested and what is not

`tests/vm/run.sh` runs this backend in a virtual machine (see [its README](../tests/vm/README.md)): login on a console,
keyboard and mouse, modes, scale and rotation, hotplug of monitors and GPUs, DPMS, VT switching, locking, direct
scanout, the hardware cursor, exit, crashes and startup errors. The GPU there is virtual but draws with the real one.
For restarts it follows what the kernel does to the monitors: a virtual one does not need time to find its signal again.

Only real hardware can show: the AMD driver's framebuffer layouts and memory bandwidth limits with several monitors,
the hardware cursor's picture, browsers whose fullscreen buffers go to the monitor directly, high refresh rates,
DisplayPort link problems, docks, suspend and resume. If something is wrong there, the log is the most useful thing to
bring back, and whether `RI3_PLANES=none` changes it.

Pointer lock/confinement, cursor shapes and presentation times have had no client test at all.

Not there yet: custom modes (`mode --custom`), adaptive sync, the pointer in screenshots, dmabuf screencopy.
