# Moving from i3

ri3 reads your i3 config as it is. What does not carry over are the X11 programs a config starts next to i3: they
set up monitors, input devices and locking through the X server, and on Wayland that is the compositor's job. This
page lists what takes their place. How to start ri3 is in [running.md](running.md).

1. Ask ri3 what it thinks of your config. `-C` checks it and exits; besides errors it lists every line that uses an
   X11-only program, with what to use instead:

       ri3 -C -c ~/.config/i3/config

2. Install the Wayland tools you need:

       sudo pacman -S xorg-xwayland swaylock swayidle grim slurp wl-clipboard

   Xwayland runs X11 apps (ri3 starts it itself). rofi has Wayland support since 2.0, `rofi -version` tells.
3. Write `~/.config/ri3/config`, which ri3 reads instead of the i3 one. It includes the i3 config and has only what
   is different, so both window managers keep working and share their bindings:

       include ~/.config/i3/config

       # Monitors, instead of xrandr. Names from xrandr work (see below).
       output DisplayPort-0 mode 2560x1440@144Hz position 0 0
       output DisplayPort-2 mode 3840x2160@60Hz scale 1.5 position 2560 0

       # Keyboard, instead of setxkbmap, /etc/X11/xorg.conf.d and numlockx
       input type:keyboard {
           xkb_layout pl
           xkb_numlock enabled
       }
       # instead of xmousepasteblock
       primary_selection disabled

       # Locking, instead of xss-lock and xset
       exec swayidle -w \
           timeout 600 'swaylock -f -c 1a1a1a' \
           timeout 630 'ri3-msg -q "output * power off"' \
           timeout 30 'pgrep -x swaylock && ri3-msg -q "output * power off"' \
           before-sleep 'swaylock -f -c 1a1a1a' \
           lock 'swaylock -f -c 1a1a1a'
       bindsym $mod+Shift+o exec swaylock -f -c 1a1a1a && ri3-msg -q 'output * power off'

       # Screenshots, instead of maim and xclip
       bindsym Print exec grim - | wl-copy -t image/png
       bindsym $mod+Shift+s exec region=$(slurp) && grim -g "$region" - | wl-copy -t image/png

## How ri3 reads an i3 config

- **A file's bindings replace those of the files it includes**, wherever the `include` stands. (In i3, the same key in
  two files is an error.) After the `include` you can also use the variables of the included file, like `$mod` above.
  Everything else adds up: `exec`, `for_window`, `assign`, `bar` blocks.
- **`exec` lines that only start X11-only programs are skipped**, for example `xss-lock`, `xset`, `numlockx` or
  `xrandr`; the log and `ri3 -C` say which. In scripts those programs run, against Xwayland, where they have no
  effect on the screen: an `xrandr` script finds no monitor of the old name, `xset dpms` prints its usage.
- **Output names** may be the ones X11 drivers use, in the config and in commands. ri3 itself says what the kernel
  says (`ri3-msg -t get_outputs`):

  | kernel and ri3 | amdgpu, radeon | modesetting, nouveau | intel | nvidia |
  | --- | --- | --- | --- | --- |
  | `DP-1` | `DisplayPort-0` | `DP-1` | `DP1` | `DP-0` |
  | `DP-3` | `DisplayPort-2` | `DP-3` | `DP3` | (use the kernel's) |
  | `HDMI-A-1` | `HDMI-A-0` | `HDMI-1` | `HDMI1` | `HDMI-0` |
  | `eDP-1` | `eDP` | `eDP-1` | `eDP1` | `eDP-0` |

  A name the kernel uses always means that output: `HDMI-A-1` is the first HDMI output, although amdgpu gives the name
  to the second. Monitors behind a DisplayPort hub and on a second GPU need the kernel's name.
- **`i3-msg`, `i3-nagbar`, `i3bar`, `i3-sensible-terminal`, `-editor` and `-pager`** lead to ri3's own programs, in
  everything ri3 starts: it puts a directory with these names first in their `PATH`
  (`$XDG_RUNTIME_DIR/ri3/bin-wayland-1`). i3 does not have to be installed. `$TERMINAL` picks the terminal, as in i3.
  In the same way `i3lock` runs swaylock with the same options, for scripts that lock the screen; without swaylock it
  shows a message that the screen is **not** locked. `nm-applet` gets the `--indicator` it needs to show its icon, and
  `pasystray` only starts if it can show one (see [tray](running.md#tray)).
- **Errors** in the config show up in a red bar at the top, like in i3, with a button to edit the file. ri3 runs with
  the rest of the config.

## What replaces what

| on i3 | on ri3 |
| --- | --- |
| `xrandr`, `autorandr`, `arandr` | `output` lines, applied when a monitor is plugged in too; `wlr-randr`, `kanshi` |
| `setxkbmap`, `xset r rate`, `xinput` | `input` blocks: [keyboard, mouse and touchpad](running.md#keyboard-mouse-and-touchpad) |
| `numlockx on` | `input type:keyboard xkb_numlock enabled` |
| `xmousepasteblock` | `primary_selection disabled` (X11 apps can still paste among themselves) |
| `xss-lock`, `xautolock`, `i3lock` | swayidle and swaylock, see below |
| `xset s`, `xset dpms` | swayidle's timeouts, `ri3-msg 'output * power off'` |
| `xsetroot -solid`, `feh --bg-fill`, `nitrogen` | the background is black; `swaybg -c '#202020'` or `swaybg -i picture.png` |
| `maim`, `scrot` | `grim`, `grim -g "$(slurp)"` for a region (maim's pictures are black here) |
| `xclip`, `xsel` | `wl-copy`, `wl-paste`; xclip still works, X11 and Wayland apps share the clipboard |
| `xdotool type`, `xdotool key` | `wtype` types into Wayland windows; xdotool only reaches X11 ones |
| `rofi -show drun`, `run`, `window`, `calc` | the same, with rofi 2 |
| `picom`, `compton` | not needed |
| `xsettingsd` | still useful for X11 apps; Wayland apps read GSettings, e.g. `gsettings set org.gnome.desktop.interface gtk-theme Adwaita-dark` |
| `xrdb -merge ~/.Xresources` | still read by X11 apps; see [Xft.dpi](#scaling) |
| `dex --autostart --environment i3` | the same |
| polkit-gnome and other polkit agents, dunst, playerctl, pactl, blueman | the same |
| `i3status \| script`, `killall -SIGUSR1 i3status` | the same |
| tray applets | `nm-applet` and `blueman-applet` the same; pasystray only knows the X11 tray, see [tray](running.md#tray) |

## Scaling

On X11 a 4K monitor is usually made readable with `Xft.dpi: 144`, and a second monitor with normal density is evened
out with `xrandr --scale 1.5x1.5`, which makes everything on it *smaller*. On Wayland every monitor simply gets the
scale it needs, and `scale 1.5` makes things *larger*. So the pair from above turns around: the 4K monitor gets
`scale 1.5`, the 1440p one none, and fonts keep the sizes they had, in the titlebars and the bar too. Positions are in
scaled pixels: the 1440p monitor is 2560 wide, and so is 3840 at 1.5.

Leave `Xft.dpi` out on ri3: X11 apps would be enlarged twice, by themselves and by the monitor's scale. If it is in
the `~/.Xresources` you share with i3, add this to the ri3 config:

    exec sleep 1 && echo 'Xft.dpi: 96' | xrdb -merge

## Locking and suspending

`swayidle` does what `xss-lock` and `xset` did together, and `swaylock` looks and works like i3lock:

- `timeout 600 …` locks after ten minutes without input. Windows that play video prevent it while they are visible.
- `timeout 630 …` turns the monitors off then; any key or the mouse turns them on again. `timeout 30 …` does that
  sooner when the screen is locked already.
- `before-sleep …` with `-w` holds a suspend back until the screen is locked, like `xss-lock --transfer-sleep-lock`.
- `lock …` handles `loginctl lock-session`.

The `exec xss-lock …` line of an i3 config is skipped, so **without swayidle the screen is not locked when the
computer suspends.** Scripts that lock the screen once after an automatic login keep working through the `i3lock` name.
Log ri3 in automatically by changing the display manager's session (LightDM: `autologin-session=ri3`).

## Apps

Nothing has to be set for apps to run on Wayland and draw sharply on a scaled monitor:

- **Chromium, Chrome** (since 140) and **Electron** apps (since Electron 38) go by `XDG_SESSION_TYPE=wayland`, which
  ri3 sets. For Electron 28 to 37 ri3 also sets `ELECTRON_OZONE_PLATFORM_HINT=auto`, unless you set it yourself.
  Older ones need `--ozone-platform=wayland`. `--ozone-platform=x11` goes back to Xwayland, if an app misbehaves.
- **Firefox, Thunderbird, GTK** apps (Thunar, xfce4-terminal, blueman): by themselves.
- **Qt** apps: with the `qt6-wayland` (or `qt5-wayland`) package.

`ri3-msg -t get_tree` shows which windows run on X11: theirs have a number as `window`.

Remote desktops and virtual machines get all keys while they have the focus, ri3's bindings included. Super+Escape takes
them back (see [remote desktops](running.md#remote-desktops-and-virtual-machines)).

Characters typed with AltGr and compose sequences (`xkb_options compose:menu`) work in all of them. Input methods for
languages that need them work through Wayland: start `fcitx5` and leave `GTK_IM_MODULE` and `QT_IM_MODULE` unset (see
[input methods](running.md#input-methods-dictation-and-programs-that-type)).

If you have an `~/.config/xdg-desktop-portal/portals.conf`, ri3's own `ri3-portals.conf` (see
[screen sharing](running.md#screen-sharing)) takes its place: copy lines like
`org.freedesktop.impl.portal.Settings=darkman` over.
