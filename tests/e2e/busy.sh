#!/bin/sh
# A blocked main thread, without Xwayland, SIGSTOP or any Wayland clients. Reading a config
# from a pipe with a silent writer keeps the reload in the same event-loop turn.
M=/src/target/debug/ri3-msg
config=/src/target/e2e/busy.config
old=$PPID
session=$(ps -o ppid= -p "$old" | tr -d ' ')
rm -f "$config"
mkfifo "$config" || exit 1
"$M" reload >/dev/null 2>&1 &
exec 3>"$config"
# Replace the FIFO for the successor. The old process already has the FIFO open.
rm "$config"
cp /src/tests/e2e/test.config "$config"
for _ in $(seq 100); do
    new=$(pgrep -x -P "$session" ri3)
    if [ -n "$new" ] && [ "$new" != "$old" ]; then break; fi
    sleep 0.2
done
exec 3>&-
if [ -n "$new" ] && [ "$new" != "$old" ] && grep -q 'has not answered for 10 seconds' /src/target/e2e/busy.log; then
    echo "ok   a blocked event loop is replaced"
else
    echo "FAIL a blocked event loop was not replaced"
fi
for _ in $(seq 50); do "$M" exit >/dev/null 2>&1 && exit 0; sleep 0.1; done
echo "FAIL the new compositor did not answer"
