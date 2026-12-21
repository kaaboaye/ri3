#!/bin/sh
# A window the layout waits for to draw its new size, and that draws other pictures meanwhile without pause (a game, a
# video), drew as fast as it could for as long as the layout waited, also all the time an edge was dragged: none of it
# is shown. Now it draws a picture or two at once, so that it answers as soon as it can, then at its monitor's pace, and
# from shortly before the moment it was last seen not ready the layout before at once again: its answer comes as quickly
# as before.
# drawing_client.py answers 20 ms late, at once, or with its next picture. Needs a long RI3_LAYOUT_TIMEOUT_MS (run-all.sh):
# a window whose answer ri3 saw come after the 30 ms a layout waits is not waited for by the next ones, and is let draw
# only at its monitor's pace (a busy machine adds 5-15 ms between the configure and the answer as ri3 sees it).
M=/src/target/debug/ri3-msg
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
windows() {
    $M -t get_tree | python3 -c '
import json, sys
def count(n):
    own = n.get("window") or n.get("app_id")
    return bool(own) + sum(map(count, n["nodes"] + n["floating_nodes"]))
print(count(json.load(sys.stdin)))'
}
wait_windows() { # count
    i=0
    while [ "$(windows)" != "$1" ] && [ $i -lt 100 ]; do sleep 0.1; i=$((i + 1)); done
    check "$1 windows" "$(windows)" "$1"
}
cpu() { awk '{ print $1 }' "/proc/$1/schedstat"; } # ns of CPU time of a process's main thread
ri3=$PPID
while [ "$(cat /proc/$ri3/comm)" != ri3 ] && [ "$ri3" -gt 1 ]; do ri3=$(awk '{ print $4 }' /proc/$ri3/stat); done
# What the answers in FILE from line FROM on say: `summary`; `count`: how many; `paced`: `yes` if they were let draw at most two pictures
# between 5 and 12 ms after their configure (median; the first answer left out: a window is let draw at once until it
# was late once), else how many; `quick`: `yes` if they waited for their turn to draw the answer while they were
# ready at most 4 ms longer than they had their turn after a picture at the quickest (medians; both grow on a busy
# machine, by 2.4 ms in a full run on a GPU; what this guards against, waiting for the monitor's pace, is up to a
# refresh of 17 ms), else how much longer.
answers() { # file from what
    tail -n +"$2" "$1" | python3 -c '
import re, statistics, sys
found = [re.match(r"answer \S+ after (\d+) pictures, ([\d.]+) ms, waited ([\d.]+) ms, turn after ([\d.]+) ms,"
                  r" let draw at (.*)", line) for line in sys.stdin]
found = [m for m in found if m]
pictures = [int(m[1]) for m in found]
waited = statistics.median([float(m[3]) for m in found] or [0])
turn = statistics.median([float(m[4]) for m in found] or [0])
let = [[float(t) for t in m[5].split()] for m in found]
if sys.argv[1] == "summary":
    print(f"{len(found)} answers, pictures: median {statistics.median(pictures or [0])}, at most {max(pictures, default=0)};"
          f" let draw the answer after {statistics.median([t[-1] for t in let] or [0]):.1f} ms, having waited"
          f" {waited:.2f} ms, turn after a picture {turn:.2f} ms (medians)")
elif sys.argv[1] == "count":
    print(len(found))
elif sys.argv[1] == "paced":
    paced = statistics.median([sum(5 <= t < 12 for t in times) for times in let[1:]] or [0])
    print("yes" if paced <= 2 else paced)
else:
    print("yes" if waited <= turn + 4 else round(waited - turn, 2))' "$3"
}
resizes() { # count
    i=0
    while [ $i -lt "$1" ]; do
        $M "resize set width $((40 + i % 2 * 20)) ppt" >/dev/null
        sleep 0.15
        i=$((i + 1))
    done
}
drag() { # count: the commands of an edge dragged, each as soon as the one before was done
    i=0
    while [ $i -lt "$1" ]; do
        $M "resize grow width $((i % 20 < 10 ? 10 : -10)) px" >/dev/null
        i=$((i + 1))
    done
    sleep 0.2
}

work=$(mktemp -d)
foot -T left sh -c 'exec sleep 120' &
wait_windows 1
for mode in "draw --late 20" "draw" "now"; do
    out="$work/$(echo "$mode" | tr -d ' -')"
    python3 /src/tests/e2e/drawing_client.py drawing --ack $mode >"$out" &
    CLIENT=$!
    wait_windows 2
    sleep 0.5
    for part in "20 resizes" "an edge dragged"; do
        lines=$(($(wc -l <"$out") + 1))
        client=$(cpu $CLIENT) own=$(cpu $ri3)
        case $part in
            20*) resizes 20 ;;
            *) drag 100 ;;
        esac
        answered=$(answers "$out" "$lines" count)
        check "--ack $mode, $part: it answers" "$([ "$part" = "20 resizes" ] && echo "$answered" || echo "$((answered > 0))")" \
            "$([ "$part" = "20 resizes" ] && echo 20 || echo 1)"
        echo "     --ack $mode, $part: $(answers "$out" "$lines" summary); CPU: client" \
            "$((($(cpu $CLIENT) - client) / 1000000)) ms, ri3 $((($(cpu $ri3) - own) / 1000000)) ms"
        check "--ack $mode, $part: at the monitor's pace while it is not about to answer" \
            "$(answers "$out" "$lines" paced)" yes
        check "--ack $mode, $part: let draw its answer as soon as before" "$(answers "$out" "$lines" quick)" yes
        [ "$(answers "$out" "$lines" paced)$(answers "$out" "$lines" quick)" = yesyes ] || tail -n +"$lines" "$out" | sed 's/^/     /'
    done
    kill $CLIENT
    wait_windows 1
done

echo "== $fails failures"
rm -rf "$work"
$M exit >/dev/null
