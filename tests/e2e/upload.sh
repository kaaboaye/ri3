#!/bin/sh
# What agent sessions are for: an agent opens a page in Chromium and uploads a file through the native file
# chooser, in its own session, while the user's window keeps the focus. Only uses what an agent has: ri3-agent.
M=/src/target/debug/ri3-msg
A="/src/target/debug/ri3-agent --session upload"
E=/src/target/e2e
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
windows() { $A windows | python3 -c "
import json, sys
for w in json.load(sys.stdin)['windows']: print(w['title'], '|', 'floating' if w['floating'] else 'tiled', *[int(v) for v in w['rect']])"; }
# wait_for PATTERN: until a window line matches
wait_for() { for _ in $(seq 100); do windows | grep -qE "$1" && return; sleep 0.1; done; echo "FAIL no window matches $1"; windows; fails=$((fails + 1)); }

DIR=$(mktemp -d)
echo "quarterly numbers" >"$DIR/report.txt"
cat >"$DIR/page.html" <<'HTML'
<title>loading</title><body style="margin:0"><input type=file style="position:absolute;left:0;top:0;width:600px;height:200px;font-size:40px"
onchange="this.files[0].text().then(t => document.title = 'got ' + this.files[0].name + ': ' + t.trim())">
<script>// Chromium drops clicks that come before the page was drawn.
onload = () => requestAnimationFrame(() => setTimeout(() => document.title = 'ready', 300))</script>
HTML

foot -T user-window sh -c 'exec sleep 120' &
/src/target/debug/ri3-agent session start upload >/dev/null
$A launch "chromium --no-sandbox --no-first-run --disable-gpu file://$DIR/page.html" >/dev/null
wait_for '^ready.*tiled'
$A left_click 60 180 >/dev/null
wait_for 'floating'
windows
check "the chooser floats at its own size" "$(windows | sed -n "s/^Open File | \(floating\) [0-9]* [0-9]* \(.*\) .*/\1/p")" floating
$A screenshot -o $E/upload-dialog.png >/dev/null
# GTK's chooser takes a path when typing starts with a slash.
$A type "$DIR/report.txt" >/dev/null
sleep 0.5
$A key Return >/dev/null
wait_for '^got'
$A screenshot -o $E/upload-done.png >/dev/null
check "the page got the file" "$(windows | sed 's/ - .*//; s/ |.*//')" "got report.txt: quarterly numbers"
check "windows in the user's session" "$($M -t get_tree | python3 -c "
import json, sys
def f(n): return ([n['name']] if n.get('window_properties') else []) + sum(map(f, n['nodes'] + n['floating_nodes']), [])
print(*sorted(f(json.load(sys.stdin))), sep=', ')")" "ri3 agent: upload, user-window"
check "the user's focus" "$($M -t get_tree | python3 -c "
import json, sys
def f(n): return n['name'] if n['focused'] else next(filter(None, map(f, n['nodes'] + n['floating_nodes'])), None)
print(f(json.load(sys.stdin)))")" user-window
/src/target/debug/ri3-agent session stop upload >/dev/null
rm -rf "$DIR"
echo "== $fails failures"
$M exit >/dev/null
