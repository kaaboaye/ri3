#!/bin/sh
# Runs every e2e scenario in a fresh headless ri3 and prints each script's output.
# Usage (from the repository root): ./dev tests/e2e/run-all.sh [NAME…]   (all scenarios, or only these, as they run here)
set -u
cd /src
cargo build -q --workspace --bins --examples || exit 1
mkdir -p target/e2e
# Runs share target/e2e (outputs, logs, generated configs): one that starts while another runs waits for it.
exec 9>target/e2e/.running
flock 9
: >target/e2e/input-extra.config # included by input.config
out=target/e2e/out
rm -rf "$out" && mkdir -p "$out"
names=""
only=" $* "
# Whether the scenario NAME is one of those asked for.
wanted() { [ "$only" = "  " ] || case "$only" in *" $1 "*) true ;; *) false ;; esac; }
# Scenarios run side by side, each with its own runtime directory (sockets, ri3 instances). Only those in $x11 have X11
# windows: the others do without Xwayland, as there are just 33 displays for all ri3s in here, agent sessions included
# (a session has X11 only if the ri3 that started it has). `$wrapper` is put in front of ri3.
wrapper=""
x11="xwayland xwayland-stuck x11-paste hung drag fullscreen move restart restart-input restart-apps shortcuts window-list ewmh moveresize x11-frames focus x11-redraw x11-sync a11y agent-mcp agent-mcp6 agent-mcp7"
run() { # name outputs config [ri3 options…]
    wanted "$1" || return 0
    name=$1 outputs=$2 config=$3
    shift 3
    case " $x11 " in *" $name "*) ;; *) set -- --no-xwayland "$@" ;; esac
    names="$names $name"
    (
        export XDG_RUNTIME_DIR="/tmp/ri3-e2e/$name"
        # What ri3 keeps is the scenario's own too. An agent session's Chromium profile is in there, by the session's
        # name (agent-mcp4 and agent-mcp4-scaled both call theirs agent-mcp4): with one profile, a Chromium gives its
        # page to the one that already runs, in the other scenario's session.
        export XDG_STATE_HOME="/tmp/ri3-e2e/state/$name"
        mkdir -p -m 700 "$XDG_RUNTIME_DIR" "$XDG_STATE_HOME"
        timeout 180 $wrapper "target/debug/${RI3_E2E_PROGRAM:-ri3}" --backend "${RI3_E2E_BACKEND:-headless}" --headless-outputs "$outputs" -c "/src/tests/e2e/$config" \
            --exec "/src/tests/e2e/$name.sh" "$@" >"$out/$name" 2>"target/e2e/$name.log" </dev/null
        echo "ri3 exited with $?" >>"$out/$name"
    ) &
}
# Scenarios that inject input run as an agent session: its socket accepts ri3-agent's input actions.
agent() { # name
    echo "--agent $1 --ipc-socket /tmp/ri3-e2e/$1/ri3/agent-$1.sock"
}
run smoke 1280x720 test.config
run layout 1280x720 test.config
run commands 1280x720 test.config
RI3_CONTROL_IDLE_MS=1000 run agent 1920x1080 agent.config $(agent agent)
run upload 1920x1080 test.config
run xwayland 1280x720 test.config
run xwayland-stuck 1280x720 test.config
# Every frame, on an output large enough to catch what X11 windows showed for one frame when they grew.
# A long timeout, so that a busy machine does not make a new window late: what is looked for is black, not speed.
RI3_LAYOUT_TIMEOUT_MS=500 RI3_HEADLESS_RECORD=/src/target/e2e/x11-frames run x11-frames 3840x2160 test.config
# Long waits, so that a busy machine does not make xterm late: what is looked for is the number of frames.
RI3_X11_HOLD_MS=300 RI3_FOCUS_WAIT_MS=3000 RI3_LAYOUT_TIMEOUT_MS=4000 RI3_HEADLESS_RECORD=/src/target/e2e/x11-redraw \
    run x11-redraw 1280x720 transactions.config
run x11-sync 1280x720 test.config
# X11 pagers, wmctrl and xdotool, compared with the real i3 on Xvfb.
run ewmh 1280x720,1024x768 ewmh.config
run moveresize 1280x720 test.config $(agent moveresize)
run protocols 1280x720 test.config
run decorations 1280x720 decorations.config
run agent-origin 1280x720 test.config
: >target/e2e/pacing-extra.config # included by pacing.config
run pacing 1280x720 pacing.config
RI3_E2E_PROGRAM=ri3-session run workspaces 1280x720,1024x768 test.config
# Apps in a sandbox: their socket is ri3-session's, or ri3's without it.
RI3_E2E_PROGRAM=ri3-session RI3_KEEPER_TEST=1 run sandbox 1280x720 sandbox.config
run sandbox-plain 1280x720 sandbox.config
run bar 1280x720 bar.config
run bar-ends 1280x720 bar.config
run outputs 1920x1080,1280x720 outputs.config
run scales 1920x1080,1280x720 outputs.config
run lock 1280x720 test.config $(agent lock)
run idle 1280x720 test.config $(agent idle)
run screencopy 1280x720 test.config $(agent screencopy)
run clipboard 1280x720 test.config
run stubborn 1280x720 test.config
: >target/e2e/selection-extra.config # included by selection.config
run selection 1280x720 selection.config
run x11-paste 1280x720 test.config
run ipc-clients 1280x720 ipc-clients.config
run input 1280x720 input.config $(agent input)
run window-list 1280x720 test.config
command -v rofi >/dev/null && run rofi 1280x720 test.config $(agent rofi)
command -v wtype >/dev/null && run typing 1280x720 test.config
run input-method 1280x720 input-method.config
# fcitx5 is started over the session bus.
wrapper="dbus-run-session --"
command -v fcitx5 >/dev/null && run fcitx 1280x720 input-method.config
wrapper=""
# Locking before a suspend and by loginctl goes through logind.
wrapper=tests/e2e/with-logind.sh
python3 -c 'import dbusmock' && run move 1280x720 move.config $(agent move)
wrapper=""
run keymap 1280x720 input.config
run drag 1280x720,1280x720 drag.config $(agent drag)
run toplevel-drag 1280x720 test.config $(agent toplevel-drag)
RI3_E2E_PROGRAM=ri3-session run session-management 1280x720 test.config
run shortcuts 1280x720 shortcuts.config $(agent shortcuts)
run mouse 1280x720 mouse.config $(agent mouse)
printf '# a comment\nfrobnicate everything\n' >target/e2e/nagbar-extra.config
PAGER=/src/tests/e2e/nagbar-editor.sh VISUAL=/src/tests/e2e/nagbar-editor.sh run nagbar 1280x720 nagbar.config $(agent nagbar)
run menus 1280x720 test.config $(agent menus)
run browser 1280x720 test.config $(agent browser)
run agent-typing 1280x720 test.config $(agent agent-typing)
run agent-input 1280x800 test.config $(agent agent-input)
run agent-timers 1280x800 test.config $(agent agent-timers)
wrapper="dbus-run-session --"
run agent-mcp 1280x720 test.config
run agent-mcp4 1280x720 test.config
run agent-mcp5 1280x720 test.config
run agent-mcp6 1280x720 test.config
run agent-mcp7 1280x720 test.config
run agent-mcp8 1280x720 test.config
run agent-mcp4-scaled 2560x1600 test.config
wrapper=""
# Services a session must not start, on a bus like the user's.
wrapper="env XDG_DATA_HOME=/tmp/ri3-e2e/session-data dbus-run-session --"
run session 1280x720 test.config
# AT-SPI accessibility tree, session privacy, and domain-verified secret typing.
wrapper="dbus-run-session --"
run a11y 1280x720 test.config
# The tray's icons come over D-Bus.
wrapper="dbus-run-session --"
run tray 1280x720 tray.config $(agent tray)
# Sound, network, Bluetooth and the rest at the end of the bar.
wrapper="tests/e2e/with-services.sh dbus-run-session --"
run controls 1280x720 controls.config $(agent controls)
wrapper=""
RI3_LAYOUT_TIMEOUT_MS=2000 run transactions 1280x720 transactions.config
run answers 1280x720 test.config
# The layout waits for the window that answers 20 ms late as long as it takes: under load ri3 saw it answer after 34 ms
# now and then, and the next layouts did not wait for a window that slow, which is not what is looked at.
RI3_LAYOUT_TIMEOUT_MS=1000 run waited-frames 1280x720 test.config
RI3_LAYOUT_TIMEOUT_MS=4000 run immediate-resize 1280x720 immediate-resize.config
RI3_LAYOUT_TIMEOUT_MS=4000 RI3_FOCUS_WAIT_MS=3000 run focus 1280x720 test.config $(agent focus)
RI3_LAYOUT_TIMEOUT_MS=4000 RI3_FOCUS_WAIT_MS=3000 run hidden-windows 1280x720,1280x720 test.config
run fullscreen 1280x720,1920x1080 fullscreen.config $(agent fullscreen)
# Under ri3-session, which keeps the apps while ri3 restarts.
RI3_E2E_PROGRAM=ri3-session run fullscreen-video 1280x720,1920x1080 fullscreen.config $(agent fullscreen-video)
RI3_E2E_PROGRAM=ri3-session run fullscreen-state 1280x720,1920x1080 fullscreen.config
# Every frame of both monitors, from a fresh recording: nothing of a window on one may show on the other.
wanted shadow && rm -rf target/e2e/shadow
RI3_HEADLESS_RECORD=/src/target/e2e/shadow run shadow 1280x720,1920x1080 fullscreen.config
RI3_E2E_PROGRAM=ri3-session run restart 1280x720 test.config
RI3_E2E_PROGRAM=ri3-session run hung 1280x720 test.config
if wanted busy; then
    rm -f target/e2e/busy.config
    cp tests/e2e/test.config target/e2e/busy.config
    RI3_E2E_PROGRAM=ri3-session run busy 1280x720 ../../target/e2e/busy.config
fi
RI3_E2E_PROGRAM=ri3-session run bar-crash 1280x720 bar.config
# Panels get their size later than ri3-session waits for it after a restart, while locked and with the monitor off.
RI3_E2E_PROGRAM=ri3-session RI3_LAYER_CONFIGURE_DELAY_MS=1500 run restart-bar 1280x720 bar.config
RI3_E2E_PROGRAM=ri3-session run restart-input 1280x720 input-method.config
RI3_E2E_PROGRAM=ri3-session run restart-windows 1280x720 test.config
RI3_E2E_PROGRAM=ri3-session RI3_HEADLESS_MONITORS=/tmp/ri3-e2e/restart-outputs/monitors run restart-outputs 1280x720,1024x768 test.config
RI3_E2E_PROGRAM=ri3-session run restart-apps 1280x720,1280x720 test.config $(agent restart-apps)
# The same under an older ri3-session, if there is one: the developer's is from their last login, and ri3 has to cope.
[ -x target/e2e/old-ri3-session ] &&
    RI3_PROGRAM=/src/target/debug/ri3 RI3_E2E_PROGRAM=../e2e/old-ri3-session run restart-windows-old 1280x720 test.config
mkdir -p /tmp/ri3-upgrade && cp target/debug/ri3 target/debug/ri3-nagbar /tmp/ri3-upgrade/
RI3_PROGRAM=/tmp/ri3-upgrade/ri3 RI3_E2E_PROGRAM=ri3-session run upgrade 1280x720 test.config
# On the GPU, where there is one (any scenario runs there with RI3_E2E_BACKEND=headless-gpu).
[ -e /dev/dri/renderD128 ] && RI3_E2E_BACKEND=headless-gpu RI3_LAYOUT_TIMEOUT_MS=2000 run fences 1280x720 transactions.config
# What goes through the desktop portal needs that, a session bus and PipeWire around ri3.
portal() { # name [config [outputs]]
    wanted "$1" || return 0
    names="$names $1"
    # A script that hangs is ended by the timeout, in the middle: its status says so, as its output does not.
    {
        timeout 180 tests/e2e/with-portal.sh debug "${3:-1280x720}" "/src/tests/e2e/$1.sh" "${2:-}" 2>&1 </dev/null
        echo "with-portal.sh exited with $?"
    } >"$out/$1" &
}
: >target/e2e/app-shortcuts-extra.config # included by app-shortcuts.config
# Each time the stream gets a new size, a frame goes out just as the consumer paused it (see screencast.sh).
RI3_CAST_FRAME_ON_PAUSE=1 portal screencast
portal screenshot screenshot.config 1920x1080,1280x720
portal remote-desktop
portal input-capture
portal portal-direct portal-direct.config
export RI3_E2E_PROGRAM=ri3-session
portal app-shortcuts app-shortcuts.config
portal app-shortcuts-chromium
command -v electron >/dev/null && portal app-shortcuts-electron
wait

for name in $names; do
    echo "===== $name"
    # Scenarios that print what happened instead of checking it themselves are compared with a recorded run.
    if [ -f "tests/e2e/expected/$name" ] && ! diff "tests/e2e/expected/$name" "$out/$name" >"$out/$name.diff"; then
        echo "FAIL output differs from tests/e2e/expected/$name" >>"$out/$name"
        cat "$out/$name.diff" >>"$out/$name"
    fi
    cat "$out/$name"
done
rm -f "$out"/*.diff
failed=$(grep -lE '^FAIL|exited with [^0]' "$out"/* | xargs -rn1 basename | tr '\n' ' ')
panicked=$(grep -l 'panicked at' target/e2e/*.log | xargs -rn1 basename | tr '\n' ' ')
echo "===== ${failed:+failed: $failed}${panicked:+panics: $panicked}"
[ -z "$failed$panicked" ] && echo "all scenarios passed"
