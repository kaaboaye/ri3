#!/bin/sh
# Session lock (ext-session-lock-v1): while locked only the lock surface is drawn (also in screenshots) and
# keys reach the locker, not apps; a locker that dies leaves the session locked; a new locker takes over and
# unlocks through the protocol. Runs as an agent session (`--agent lock`) so keys can be injected.
A="/src/target/debug/ri3-agent --session lock"
T=/src/target/debug/examples/test_client
P="python3 /src/tests/e2e/png.py"
E=/src/target/e2e
rm -f $E/lock-* /tmp/ri3-unlock-*
shot() { /src/target/debug/ri3-agent user-screenshot -o $E/lock-$1.png >/dev/null; echo "$1: $($P $E/lock-$1.png)"; }

foot -T victim sh -c "cat > $E/lock-victim.txt" &
sleep 1.5
$A type before >/dev/null; $A key Return >/dev/null
shot unlocked

$T lock /tmp/ri3-unlock-1 > $E/lock-locker1.txt &
LOCKER=$!
sleep 1
$A type secret >/dev/null; $A key Return >/dev/null
sleep 0.3
shot locked
echo "locker 1 saw: $(tr '\n' ' ' < $E/lock-locker1.txt)"

kill -9 $LOCKER; wait $LOCKER 2>/dev/null
sleep 0.3
$A type still >/dev/null; $A key Return >/dev/null
shot locker-dead

$T lock /tmp/ri3-unlock-2 > $E/lock-locker2.txt &
sleep 1
shot new-locker
touch /tmp/ri3-unlock-2
sleep 0.5
echo "locker 2 saw: $(tr '\n' ' ' < $E/lock-locker2.txt)"
$A type after >/dev/null; $A key Return >/dev/null
sleep 0.3
shot after-unlock
echo "the app got: $(tr '\n' ' ' < $E/lock-victim.txt)"

# The real thing: swaylock draws its indicator only if it gets frame callbacks. It cannot check a password here,
# so this leaves the session locked.
swaylock -f -c 0000ff; echo "swaylock -f exit $?"; sleep 0.3
shot swaylock
$A type x >/dev/null; sleep 0.2
shot swaylock-first-key
$A key BackSpace >/dev/null; sleep 0.2
shot swaylock-backspace
cmp -s $E/lock-swaylock-first-key.png $E/lock-swaylock-backspace.png && echo "FAIL: swaylock stopped drawing"
rm -f /tmp/ri3-unlock-*
/src/target/debug/ri3-msg exit >/dev/null
