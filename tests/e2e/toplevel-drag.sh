#!/bin/sh
# xdg-toplevel-drag-v1: dragging a detached window floats it under the cursor, dropping outside tiles it where i3
# would place a new window under the cursor, dropping back on a tab bar reattaches it, Escape cancels and reverts,
# protocol errors are enforced, and real Chromium detaches and reattaches tabs.
# Runs as an agent session (see run-all.sh).
A="/src/target/debug/ri3-agent --session toplevel-drag"
M=/src/target/debug/ri3-msg
C=/src/target/debug/examples
work=$(mktemp -d /dev/shm/ri3-toplevel-drag.XXXXXX)
fails=0

check() { # NAME WANTED COMMAND…
    name=$1 want=$2
    shift 2
    for _ in $(seq 50); do
        got=$("$@")
        [ "$got" = "$want" ] && echo "ok   $name: $got" && return
        sleep 0.1
    done
    echo "FAIL $name: got '$got', want '$want'"
    fails=$((fails + 1))
}

tree_info() {
    $M -t get_tree | python3 -c "
import json, sys
def walk(n, ws=None):
    if n.get('type') == 'workspace': ws = n.get('name')
    if n.get('name') == '$1':
        r, w = n['rect'], n['window_rect']
        print(f\"{ws} {n.get('floating')} {r['x']+w['x']},{r['y']+w['y']}\")
        return True
    for c in n.get('nodes', []) + n.get('floating_nodes', []):
        if walk(c, ws): return True
    return False
if not walk(json.load(sys.stdin)): print('none')
"
}

window_order() {
    $M -t get_tree | python3 -c "
import json, sys
out = []
def walk(n, ws=None):
    if n.get('type') == 'workspace': ws = n.get('name')
    if ws == '$1' and n.get('app_id') and not n.get('floating', '').endswith('_on'):
        out.append(n.get('name'))
    for c in n.get('nodes', []): walk(c, ws)
walk(json.load(sys.stdin))
print(' '.join(out))
"
}

chromium_count() {
    $M -t get_tree | python3 -c "
import json, sys
n = 0
def walk(c):
    global n
    if c.get('app_id') == 'chromium' or (c.get('window_properties') or {}).get('class') == 'chromium':
        n += 1
    for ch in c.get('nodes', []) + c.get('floating_nodes', []): walk(ch)
walk(json.load(sys.stdin))
print(n)
"
}

chromium_floating() {
    $M -t get_tree | python3 -c "
import json, sys
res = []
def walk(c):
    if c.get('app_id') == 'chromium' or (c.get('window_properties') or {}).get('class') == 'chromium':
        res.append(c.get('floating'))
    for ch in c.get('nodes', []) + c.get('floating_nodes', []): walk(ch)
walk(json.load(sys.stdin))
print(' '.join(sorted(res)))
"
}

down() { $A left_mouse_down "$1" "$2" >/dev/null; }
move() { $A mouse_move "$1" "$2" >/dev/null; }
up() { $A left_mouse_up >/dev/null; }

# 1. Protocol error enforcement.
check "invalid_source error" "error invalid_source ok" "$C/toplevel_drag_client" error invalid_source
check "toplevel_attached error" "error toplevel_attached ok" "$C/toplevel_drag_client" error toplevel_attached

# ongoing_drag error needs an active pointer grab/drag.
$C/toplevel_drag_client error ongoing_drag >"$work/err" 2>/dev/null &
check "error window opens" "1 user_off 0,0" sh -c "tree_info_raw=\$($M -t get_tree); echo \"\$tree_info_raw\" | python3 -c 'import json,sys; d=json.load(sys.stdin); print(\"1 user_off 0,0\" if \"err-win\" in json.dumps(d) else \"none\")'"
sleep 0.2
down 100 30
check "ongoing_drag error" "error ongoing_drag ok" cat "$work/err"
up; sleep 0.2

# 2. Protocol client: detach, follow cursor, drop outside -> tile under cursor.
$C/toplevel_drag_client main browser-win 205080 >"$work/client" 2>&1 &
check "browser window opens" "browser-win" window_order 1
foot -T right-term sh -c 'exec sleep 120' &
check "second tiled window opens" "browser-win right-term" window_order 1
sleep 0.2

# Press inside browser-win's tab bar (left half: x=0..640, y=0..60), drag into right-term (x=900, y=300).
move 200 30; down 200 30
sleep 0.1
move 200 120
check "detached floats at offset (40,20)" "1 user_on 160,100" tree_info detached-tab
move 900 300
check "detached follows pointer" "1 user_on 860,280" tree_info detached-tab
up
check "dropped outside tiles next to window under cursor" "browser-win right-term detached-tab" window_order 1
check "detached is now tiled" "1 user_off" sh -c "tree_info=\$(echo \"\$($M -t get_tree)\" | python3 -c \"
import json,sys
def f(n,ws=None):
    if n.get('type')=='workspace': ws=n.get('name')
    if n.get('name')=='detached-tab': print(ws, n.get('floating')); return True
    return any(f(c,ws) for c in n.get('nodes',[])+n.get('floating_nodes',[]))
f(json.load(sys.stdin))
\"); echo \"\$tree_info\""
$M '[title="detached-tab"] kill' >/dev/null
check "detached closed" "browser-win right-term" window_order 1

# 3. Drop back onto the browser's tab bar -> reattaches and closes without any intermediate layout change.
move 200 30; down 200 30
sleep 0.1
move 200 150
check "detached for reattach" "1 user_on 160,130" tree_info detached-tab
move 200 30
sleep 0.15
before_resizes=$(grep -c '^main_resize ' "$work/client" || true)
up
check "dropped on tab bar reattaches" "none" tree_info detached-tab
check "reattached event logged" "yes" sh -c "grep -q '^reattached$' '$work/client' && echo yes || echo no"
sleep 0.15
check "no intermediate layout change on reattach" "$before_resizes" sh -c "grep -c '^main_resize ' '$work/client' || true"

# 4. Escape cancels without drop -> client reverts and closes detached window.
move 200 30; down 200 30
sleep 0.1
move 800 300
check "detached before cancel" "1 user_on 760,280" tree_info detached-tab
$A key Escape >/dev/null
check "Escape reverts detached window" "none" tree_info detached-tab
check "cancelled without drop logged" "yes" sh -c "grep -q '^cancelled reverted$' '$work/client' && echo yes || echo no"
up; sleep 0.2

# 5. Switch workspace mid-drag -> detached follows to workspace 2 and tiles there on drop.
move 200 30; down 200 30
sleep 0.1
move 400 250
check "detached before ws switch" "1 user_on 360,230" tree_info detached-tab
$M 'workspace 2' >/dev/null
sleep 0.2
move 450 300
check "detached followed to workspace 2" "2 user_on 410,280" tree_info detached-tab
up
check "dropped on workspace 2 tiles there" "detached-tab" window_order 2
$M '[title="detached-tab"] kill; workspace 1' >/dev/null

# 5b. Drag an existing tiled window to workspace 2 and press Escape -> returns to workspace 1 in its original spot.
$M '[title="browser-win"] focus' >/dev/null
$C/toplevel_drag_client drag-self self-win 407040 >"$work/self" 2>&1 &
check "self-win opens between browser-win and right-term" "browser-win self-win right-term" window_order 1
sleep 0.2
# self-win is the middle tile (x ~ 426..852); drag from its top bar (x=550, y=30).
move 550 30; down 550 30
sleep 0.15
$M 'workspace 2' >/dev/null
sleep 0.15
move 500 250
check "self-win floats on workspace 2 during drag" "2 user_on 460,230" tree_info self-win
$A key Escape >/dev/null
check "Escape returns self-win to workspace 1 in original position" "browser-win self-win right-term" window_order 1
up; sleep 0.2

$M '[app_id="toplevel_drag_client"] kill; [title="right-term"] kill' >/dev/null
sleep 0.3

# 6. Real Chromium: open two tabs, drag the second tab out -> floats, drop -> tiles; drag back -> reattaches.
cat >"$work/a.html" <<'HTML'
<title>TabA</title><body>Tab A</body>
HTML
cat >"$work/b.html" <<'HTML'
<title>TabB</title><body>Tab B</body>
HTML
chromium --no-sandbox --test-type --no-first-run "--user-data-dir=$work/profile" \
    "file://$work/a.html" "file://$work/b.html" >/src/target/e2e/toplevel-drag-chromium.log 2>&1 &
check "Chromium opens" 1 chromium_count
for _ in $(seq 100); do
    $M -t get_tree | grep -q 'TabB' && break
    sleep 0.1
done
sleep 0.5

# Drag TabB (second tab in Chromium's tab strip) relative to Chromium's content origin.
set -- $($M -t get_tree | python3 -c "
import json, sys
def f(n):
    if n.get('app_id') == 'chromium': return n
    return next(filter(None, map(f, n.get('nodes', []) + n.get('floating_nodes', []))), None)
n = f(json.load(sys.stdin))
print(n['rect']['x'] + n['window_rect']['x'], n['rect']['y'] + n['window_rect']['y'])
")
cx=$1 cy=$2
move $((cx + 310)) $((cy + 20)); down $((cx + 310)) $((cy + 20))
sleep 0.15
move $((cx + 310)) $((cy + 70)); sleep 0.1
move $((cx + 450)) $((cy + 220)); sleep 0.2
move $((cx + 600)) $((cy + 300))
check "Chromium detached tab is floating while dragged" "auto_off user_on" chromium_floating
up
check "Chromium detached tab tiles after drop" "auto_off user_off" chromium_floating
check "Chromium now has two windows" 2 chromium_count

# Now drag TabB (the single tab in the right Chromium window) back onto the left Chromium window's tab strip.
sleep 0.3
set -- $($M -t get_tree | python3 -c "
import json, sys
wins = []
def f(n):
    if n.get('app_id') == 'chromium':
        r, w = n['rect'], n['window_rect']
        wins.append((r['x'] + w['x'], r['y'] + w['y']))
    for c in n.get('nodes', []) + n.get('floating_nodes', []): f(c)
f(json.load(sys.stdin))
wins.sort()
print(wins[0][0], wins[0][1], wins[1][0], wins[1][1])
")
w1x=$1 w1y=$2 w2x=$3 w2y=$4
move $((w2x + 100)) $((w2y + 20)); down $((w2x + 100)) $((w2y + 20))
sleep 0.15
move $((w2x + 50)) $((w2y + 20)); sleep 0.1
move $((w1x + 250)) $((w1y + 20)); sleep 0.2
up
check "Chromium reattaches tab back to original window" 1 chromium_count

$M '[app_id="chromium"] kill' >/dev/null
sleep 0.3
echo "== $fails failures"
rm -rf "$work"
$M exit >/dev/null
