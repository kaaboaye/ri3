#!/bin/sh
# The ri3 program is replaced while it runs. A version that does not work makes ri3-session go back to the one that
# did; a good one takes over. Apps stay either way. Runs under ri3-session with RI3_PROGRAM=$PROGRAM.
M=/src/target/debug/ri3-msg
PROGRAM=/tmp/ri3-upgrade/ri3
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
SESSION=$(awk '{ print $4 }' "/proc/$PPID/stat")
[ "$(cat "/proc/$SESSION/comm")" = ri3-session ] || SESSION=$(pgrep -o -x ri3-session)
ri3_pid() { pgrep -x ri3 -P "$SESSION"; }
replace() { # file: like a package manager does, the running program keeps the old one
    cp "$1" "$PROGRAM.new" && mv "$PROGRAM.new" "$PROGRAM"
}
restart() {
    old=$(ri3_pid)
    $M restart >/dev/null
    for _ in $(seq 100); do
        new=$(ri3_pid)
        [ -n "$new" ] && [ "$new" != "$old" ] && $M -t get_version >/dev/null 2>&1 && break
        sleep 0.1
    done
    sleep 0.7
}
runs() { # which file ri3 runs
    readlink "/proc/$(ri3_pid)/exe" | sed 's/.*(deleted)/the old one/; s|^/tmp/ri3-upgrade/ri3$|the new one|'
}
windows() { $M -t get_tree | grep -o '"class":"foot"' | wc -l; }

foot sh -c 'sleep 100' &
APP=$!
sleep 1
replace /usr/bin/false
restart
check "a version that does not start" "$(runs)" "the old one"
check "the user is told" "$(pkill -x ri3-nagbar -P "$(ri3_pid)" && echo yes)" yes
check "the window is still there" "$(windows)" 1
replace /usr/bin/sleep # ends with an error about its arguments
restart
check "another one" "$(runs)" "the old one"
replace /src/target/debug/ri3
restart
check "a good one" "$(runs)" "the new one"
check "the window is still there" "$(windows)" 1
check "and its app" "$(kill -0 $APP && echo runs)" runs
echo "== $fails failures"
$M exit >/dev/null
