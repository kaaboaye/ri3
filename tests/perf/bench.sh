#!/bin/sh
# Resource benchmark, run inside a headless ri3 (see tests/perf/README.md).
# Prints CPU (% of one core) and RSS for ri3 and its helper processes in several scenarios.
set -u
B=/src/target/release
M=$B/ri3-msg
HZ=$(getconf CLK_TCK)
RI3=$(pgrep -o -x ri3)

ticks() { awk '{print $14 + $15}' "/proc/$1/stat" 2>/dev/null || echo 0; }
rss_kb() { awk '/^VmRSS/ {print $2}' "/proc/$1/status" 2>/dev/null || echo 0; }
# Private memory of the process itself, the fair number to compare: shared mappings (clients' buffers) left out.
private_kb() { awk '/^[0-9a-f]+-[0-9a-f]+ / {shared = substr($2, 4, 1) == "s"} /^Private_(Clean|Dirty):/ && !shared {s += $2} END {print s + 0}' "/proc/$1/smaps" 2>/dev/null || echo 0; }
# cpu_pct PID SECONDS
cpu_pct() {
    a=$(ticks "$1"); sleep "$2"; b=$(ticks "$1")
    awk -v a="$a" -v b="$b" -v s="$2" -v hz="$HZ" 'BEGIN { printf "%.2f", (b - a) * 100 / (s * hz) }'
}
wakeups() { # voluntary+involuntary context switches over SECONDS
    a=$(awk '/ctxt_switches/ {s += $2} END {print s}' "/proc/$1/status"); sleep "$2"
    b=$(awk '/ctxt_switches/ {s += $2} END {print s}' "/proc/$1/status")
    echo $(( (b - a) / $2 ))
}
report() { # label
    printf '%-34s cpu %6s%%  rss %4s MB  private %4s MB  wakeups/s %s\n' "$1" "$(cpu_pct "$RI3" 5)" \
        "$(( $(rss_kb "$RI3") / 1024 ))" "$(( $(private_kb "$RI3") / 1024 ))" "$(wakeups "$RI3" 3)"
}

sleep 2
report "idle, empty desktop"
XW=$(pgrep -o Xwayland); [ -n "$XW" ] && echo "  Xwayland rss $(( $(rss_kb "$XW") / 1024 )) MB" || echo "  Xwayland not running"

for i in $(seq 1 10); do foot -T "t$i" sh -c 'sleep 600' & done
sleep 4
report "idle, 10 foot windows"
$M layout tabbed >/dev/null
report "idle, 10 windows tabbed"

weston-simple-shm >/dev/null 2>&1 &
ANIM=$!
sleep 2
report "1 window animating at 60 fps"
kill $ANIM

$B/ri3-agent session start bench >/dev/null
sleep 3
SESSION=$(pgrep -f -- "--agent bench" | while read p; do [ "$(cat /proc/$p/comm)" = ri3 ] && echo $p; done | head -1)
echo "agent session (hidden), idle:"
printf '  session ri3: cpu %s%%  rss %s MB\n' "$(cpu_pct "$SESSION" 5)" "$(( $(rss_kb "$SESSION") / 1024 ))"
total=0
for p in $(pgrep -g "$(ps -o pgid= -p "$SESSION" | tr -d ' ')"); do
    total=$(( total + $(rss_kb "$p") ))
    printf '    %-20s %6s MB\n' "$(cat /proc/$p/comm)" "$(( $(rss_kb "$p") / 1024 ))"
done
echo "  whole session: $(( total / 1024 )) MB"
$B/ri3-agent --session bench launch "foot -T agent sh -c 'sleep 600'" >/dev/null
sleep 2
printf '  with a terminal: cpu %s%%  rss %s MB\n' "$(cpu_pct "$SESSION" 5)" "$(( $(rss_kb "$SESSION") / 1024 ))"
report "user ri3 while session idles"

start=$(date +%s%N)
for i in $(seq 1 200); do $M nop >/dev/null; done
end=$(date +%s%N)
echo "ipc: $(( (end - start) / 200000 )) us per ri3-msg round trip (incl. process start)"
start=$(date +%s%N); $M -t get_tree >/dev/null; end=$(date +%s%N)
echo "ipc: get_tree $(( (end - start) / 1000 )) us"

$B/ri3-agent session stop bench >/dev/null
sleep 3

swayidle -w timeout 3600 true timeout 7200 true & IDLE=$!
sleep 1
report "swayidle waiting, 10 windows"
weston-simple-shm >/dev/null 2>&1 & ANIM=$!
sleep 1
swaylock -f -c 000000
report "locked, animation behind the lock"
kill $ANIM $IDLE
report "locked"
$M exit >/dev/null
