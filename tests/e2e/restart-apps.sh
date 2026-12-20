#!/bin/sh
# Real apps over restarts under ri3-session, on two monitors: foot, xterm (X11), xfce4-terminal, GTK 4, GTK 3 on Wayland and on
# X11, and Chromium keep their places, the focus, their marks and where they float, still take what is typed and show a
# picture, also when ri3 restarts while a GTK context menu or dialog is open, a window opens, one is fullscreen or being
# dragged. Runs as an agent session, whose ri3-agent types and clicks.
A="/src/target/debug/ri3-agent --session restart-apps"
M=/src/target/debug/ri3-msg
LOG=/src/target/e2e/restart-apps.log
W=$(mktemp -d /dev/shm/ri3-restart-apps.XXXXXX)
H="python3 /src/tests/e2e/restart_apps.py"
fails=0
check() { # NAME WANT COMMAND…: waits until the command prints that
    name=$1 want=$2
    shift 2
    for _ in $(seq 80); do
        got=$("$@" 2>/dev/null)
        [ "$got" = "$want" ] && echo "ok   $name: $(echo "$got" | head -n 1)" && return
        sleep 0.1
    done
    echo "FAIL $name: got '$got', want '$want'"
    fails=$((fails + 1))
}
SESSION=$(awk '{ print $4 }' "/proc/$PPID/stat")
[ "$(cat "/proc/$SESSION/comm")" = ri3-session ] || SESSION=$(pgrep -o -x ri3-session)
ri3_pid() { pgrep -x ri3 -P "$SESSION"; }
restart() {
    old=$(ri3_pid)
    $M restart >/dev/null
    # The successor starts while the old ri3 still answers IPC. During a
    # drag the latter waits up to two seconds for the button to come up.
    for _ in $(seq 100); do
        if ! kill -0 "$old" 2>/dev/null && $M -t get_version >/dev/null 2>&1; then
            break
        fi
        sleep 0.1
    done
    if kill -0 "$old" 2>/dev/null || ! $M -t get_version >/dev/null 2>&1; then
        echo "FAIL no other ri3 after the restart"
        fails=$((fails + 1))
    fi
    # The keeper gives windows a second to come back.
    sleep 1.5
}
places() { $M -t get_tree | $H places; }
# What may change: which window has the focus.
unfocused() { places | sed 's/ focused$//'; }
shows() { places | grep -c "^$1"; }
count() { $M -t get_tree | jq "[.. | objects | select(.name? == \"$1\")] | length"; }
# Whether every shown window shows something but black, once (the pictures take a second to read).
pictures() { # NAME
    grim -o HEADLESS-1 "$W/HEADLESS-1.png" && grim -o HEADLESS-2 "$W/HEADLESS-2.png"
    black=$($M -t get_tree | $H black "$W")
    if [ "$black" = none ]; then echo "ok   $1"; else echo "FAIL $1: black are $black"; fails=$((fails + 1)); fi
}
title() { $M -t get_tree | jq -r ".. | objects | select(.marks? // [] | index(\"$1\")) | .name"; }
# Types WORD into the window marked MARK.
typed() { # MARK WORD
    $M "[con_mark=\"^$1\$\"] focus" >/dev/null
    $A type "$2" >/dev/null
    case $1 in gtk|gtk4|gtkx11|chromium) ;; *) $A key Return >/dev/null ;; esac
}
# Whether the last thing the app of the window marked MARK got has WORD in it.
got() { # MARK WORD
    case $1 in
        chromium) title chromium | grep -c "$2" ;;
        *) tail -n 1 "$W/$1" | grep -c "$2" ;;
    esac
}
everyone_types() { # WORD: into every window, which all get it
    for mark in foot xterm float gtk gtk4 gtkx11 xfce chromium; do
        typed $mark "$1$mark"
        check "$mark takes the keyboard" 1 got $mark "$1$mark"
    done
}
mark_new() { # MARK TITLE: marks the window called TITLE once it is there
    check "$2 is open" 1 count "$2"
    $M "[title=\"^$2\$\"] mark $1" >/dev/null
}

# Workspace 1 on the right monitor: terminals and a floating one. Workspace 2 on the left: GTK on Wayland and on X11 in
# tabs. Workspace 3, hidden: xfce4-terminal and Chromium.
$M 'workspace 1; move workspace to output HEADLESS-2' >/dev/null
foot -T foot sh -c "cat >$W/foot" &
mark_new foot foot
xterm -T xterm -e sh -c "cat >$W/xterm" &
mark_new xterm xterm
foot -T float sh -c "cat >$W/float" &
float_pid=$!
mark_new float float
$M '[con_mark="^float$"] floating enable, resize set 400 300, move position 1500 200' >/dev/null
$M 'workspace 3' >/dev/null
xfce4-terminal --disable-server -T xfce --dynamic-title-mode=none --color-bg=#204020 -x sh -c "cat >$W/xfce" >/dev/null 2>&1 &
mark_new xfce xfce
page="data:text/html,<title>chromium</title><textarea autofocus oninput='document.title=this.value'></textarea>"
chromium --no-sandbox --test-type --no-first-run "--user-data-dir=$W/chromium" --app="$page" >"$W/chromium.log" 2>&1 &
mark_new chromium chromium
$M 'workspace 2; move workspace to output HEADLESS-1' >/dev/null
/src/tests/e2e/entry_gtk.py gtk dialog >"$W/gtk" 2>/dev/null &
mark_new gtk gtk
$M 'layout tabbed' >/dev/null
GSK_RENDERER=cairo /src/tests/e2e/entry_gtk.py gtk4 gtk4 >"$W/gtk4" 2>"$W/gtk4.log" &
mark_new gtk4 gtk4
GDK_BACKEND=x11 /src/tests/e2e/entry_gtk.py gtkx11 dialog >"$W/gtkx11" 2>/dev/null &
mark_new gtkx11 gtkx11
check "two monitors" 1 shows "HEADLESS-1 shows 2"
sleep 1 # a busy machine: the apps that just opened draw and take the keyboard
everyone_types a
$M '[con_mark="^xterm$"] focus' >/dev/null
sleep 0.5

before=$(places)
pictures "nothing is black"
restart
check "after a restart every window is in its place" "$before" places
pictures "and shows a picture"
everyone_types b

# A GTK context menu is open: its popup goes with the restart, the window stays and takes the keyboard.
$M '[con_mark="^gtk$"] focus' >/dev/null
sleep 0.3
before=$(places)
# shellcheck disable=SC2046
$A right_click $($M -t get_tree | $H rect gtk) >/dev/null
sleep 0.5
restart
check "after a restart with a context menu open" "$before" places
typed gtk cmenu
check "GTK takes the keyboard again" 1 got gtk cmenu
typed foot cmenufoot
check "and so do others" 1 got foot cmenufoot

# A GTK dialog is open: it comes back over its window with the focus.
$M '[con_mark="^gtk$"] focus' >/dev/null
$A key ctrl+a >/dev/null
$A type dialog >/dev/null
mark_new dialog "gtk dialog"
$M '[con_mark="^dialog$"] focus' >/dev/null
sleep 1 # until it has chosen its size
before=$(places)
restart
check "after a restart with a dialog open" "$before" places
$A type indialog >/dev/null
check "the dialog takes the keyboard" 1 sh -c "tail -n 1 $W/gtk | grep -c \"dialog 'indialog'\""
$M '[con_mark="^dialog$"] kill' >/dev/null
check "and can be closed" 0 count "gtk dialog"

# The same with GTK on X11, whose dialog is a transient X11 window.
$M '[con_mark="^gtkx11$"] focus' >/dev/null
$A key ctrl+a >/dev/null
$A type dialog >/dev/null
mark_new dialogx11 "gtkx11 dialog"
$M '[con_mark="^dialogx11$"] focus' >/dev/null
sleep 1
before=$(places)
restart
check "after a restart with an X11 dialog open" "$before" places
$A type inx11dialog >/dev/null
check "the X11 dialog takes the keyboard" 1 sh -c "tail -n 1 $W/gtkx11 | grep -c \"dialog 'inx11dialog'\""
$M '[con_mark="^dialogx11$"] kill' >/dev/null
check "and can be closed" 0 count "gtkx11 dialog"

# Chromium's own context menu is open.
$M '[con_mark="^chromium$"] focus' >/dev/null
sleep 0.3
before=$(places)
# shellcheck disable=SC2046
$A right_click $($M -t get_tree | $H rect chromium) >/dev/null
sleep 0.5
restart
check "after a restart with Chromium's menu open" "$before" places
$A key Escape >/dev/null
typed chromium cmenuchromium
check "Chromium takes the keyboard again" 1 got chromium cmenuchromium

# A window waits in the scratchpad; another is being resized.
$M '[con_mark="^xterm$"] move scratchpad' >/dev/null
$M '[con_mark="^foot$"] focus, resize set width 300 px' >/dev/null
restart
check "after a restart in the middle of a resize" 1 shows "xterm on __i3_scratch"
$M '[con_mark="^xterm$"] scratchpad show' >/dev/null
check "the scratchpad window comes floating" 1 shows "xterm on 1 (HEADLESS-2) floating"
typed xterm fromscratch
check "and takes the keyboard" 1 got xterm fromscratch
$M '[con_mark="^xterm$"] floating disable' >/dev/null
pictures "after a resize every window shows a picture"

# A window is opening while ri3 restarts.
before=$(places)
$M '[con_mark="^foot$"] focus' >/dev/null
$M 'exec foot -T late sleep 100' >/dev/null
restart
check "a window that opened during a restart is there once" 1 count late
$M '[title="^late$"] kill' >/dev/null
check "the others in their places" "$(echo "$before" | sed 's/ focused$//')" unfocused

# A window is fullscreen as it asked (F11).
$M '[con_mark="^xfce$"] focus' >/dev/null
$A key F11 >/dev/null
check "xfce4-terminal is fullscreen" 1 shows "xfce .* fullscreen"
before=$(places)
restart
check "after a restart it still is" "$before" places
pictures "and shows a picture"
typed xfce fullxfce
check "and takes the keyboard" 1 got xfce fullxfce
$A key F11 >/dev/null
check "and can leave fullscreen" 0 shows "xfce .* fullscreen"

# The floating window is being dragged by its title while ri3 restarts (on the left monitor, where the agent's
# coordinates are the layout's).
$M 'workspace 1; move workspace to output HEADLESS-1' >/dev/null
$M '[con_mark="^float$"] focus, move position 200 200' >/dev/null
sleep 0.3
$A left_mouse_down 300 210 >/dev/null
$A mouse_move 350 255 >/dev/null
# Keep foot from processing the old leave or the new enter until after the
# first line is sent. The session can restore its surface without its help.
kill -STOP "$float_pid"
restart
$A mouse_move 400 305 >/dev/null
$A left_mouse_up >/dev/null
check "the dragged window stays floating on a monitor" 1 shows "float on 1 (HEADLESS-1) floating"
typed float dragged
kill -CONT "$float_pid"
check "and takes the keyboard even if it reads the enter late" 1 got float dragged
everyone_types c

check "no app lost its connection" 0 grep -c "protocol error\|did not come back" "$LOG"
echo "== $fails failures"
rm -rf "$W"
$M exit >/dev/null
