#!/bin/sh
# Moving from i3: an i3 config that starts X11 programs (move-i3.config), and a ri3 config around it
# (move.config). Nothing X11-only is started or complained about, the ri3 config's bindings win, and what replaces
# the X11 programs does their job: NumLock, no middle-click paste, screenshots, locking by logind and before
# suspending (swayidle), and scripts that call i3lock. Runs as an agent session (`--agent move`) so keys can be
# injected, in with-logind.sh.
A="/src/target/debug/ri3-agent --session move"
M=/src/target/debug/ri3-msg
T=/src/target/debug/examples/test_client
P="python3 /src/tests/e2e/png.py"
E=/src/target/e2e
login1() { gdbus call --system -d org.freedesktop.login1 "$@"; }
inhibitors() { login1 -o /org/freedesktop/login1 -m org.freedesktop.login1.Manager.ListInhibitors | grep -o "'sleep', 'swayidle'[^)]*'delay'" || echo none; }
screen() { /src/target/debug/ri3-agent user-screenshot -o $E/move-$1.png >/dev/null; $P $E/move-$1.png 640 400; }
wait_for() { i=0; while [ $i -lt 50 ]; do eval "$1" && return 0; sleep 0.1; i=$((i + 1)); done; echo "FAIL: waited in vain for: $1"; }
# Processes of this scenario; others run at the same time.
mine() { for p in $(pgrep -x "$1"); do grep -qz "^XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR\$" /proc/$p/environ 2>/dev/null && echo "$p"; done; }
# Whether the process ended (a child that ended is a zombie until it is waited for).
ended() { [ "$(cut -d' ' -f3 /proc/$1/stat 2>/dev/null || echo Z)" = Z ]; }
# Unlocks by taking over from swaylock, which could not check a password here. The file that makes the locker unlock
# is in this scenario's runtime directory: lock.sh deleted /tmp/ri3-unlock-* while this one's locker waited for it.
unlock() {
    kill $(mine swaylock); rm -f $XDG_RUNTIME_DIR/unlock
    $T lock $XDG_RUNTIME_DIR/unlock >$E/move-locker.txt & LOCKER=$!
    wait_for "grep -q locked $E/move-locker.txt"
    touch $XDG_RUNTIME_DIR/unlock
    # A locker that does not end fails after 5 s and says where things are, not at the scenario's limit (once lock.sh
    # had deleted its file).
    wait_for "ended $LOCKER"
    ended $LOCKER || {
        echo "     locker: $(tr '\n' ' ' <$E/move-locker.txt)"
        grep -o 'ri3::lock.*' $E/move.log | tail -n 4 | sed 's/^/     /'
        ps -o pid=,stat=,wchan:24=,args= -p "$(echo $(mine swaylock) $LOCKER $(mine ri3) | tr ' ' ,)" | sed 's/^/     /'
        kill $LOCKER
    }
    wait $LOCKER; rm -f $XDG_RUNTIME_DIR/unlock
}

sleep 2
echo "not started: $(grep -o '[a-z0-9-]* only works on X11, not starting it' $E/move.log | cut -d' ' -f1 | tr '\n' ' ')"
echo "errors on the screen: $(mine ri3-nagbar | wc -l)"

$A key KP_End >/dev/null; $A key KP_Home >/dev/null; $A key altgr+s >/dev/null; $A key Return >/dev/null
sleep 0.3; echo "keypad and AltGr+s: $(cat $E/move-typed.txt)"

wl-copy clipboard; wl-copy --primary selected; sleep 0.2
echo "clipboard: $(wl-paste 2>&1), primary selection: $(wl-paste --primary 2>&1)"
$A key Print >/dev/null; wait_for 'wl-paste -l | grep -q image/png'
echo "Print copied $(wl-paste -t image/png | head -c 4 | tail -c 3)"

wait_for '[ "$(inhibitors)" != none ]'
echo "before sleeping: $(inhibitors)"
login1 -o /org/freedesktop/login1 -m org.freedesktop.DBus.Mock.EmitSignal org.freedesktop.login1.Manager PrepareForSleep b '[<true>]' >/dev/null
wait_for '[ "$(inhibitors)" = none ]'
echo "going to sleep: screen $(screen sleep), inhibitors: $(inhibitors)"
login1 -o /org/freedesktop/login1 -m org.freedesktop.DBus.Mock.EmitSignal org.freedesktop.login1.Manager PrepareForSleep b '[<false>]' >/dev/null
wait_for '[ "$(inhibitors)" != none ]'
echo "woke up: $(inhibitors)"
unlock; echo "unlocked: screen $(screen unlocked)"

login1 -o /org/freedesktop/login1/session/auto -m org.freedesktop.login1.Session.Lock >/dev/null
wait_for '[ "$(screen lock-session)" = 1a1a1a ]'
echo "loginctl lock-session: screen $(screen lock-session)"
unlock
$A key super+shift+o >/dev/null; sleep 1
echo "the binding that locks: screen $(screen binding), $($T power get)"
$M 'output * power on' >/dev/null; unlock
i3lock -c 1a1a1a; STATUS=$?
wait_for '[ "$(screen i3lock)" = 1a1a1a ]'; echo "a script with i3lock: exit $STATUS, screen $(screen i3lock)"
unlock
$M exit >/dev/null
