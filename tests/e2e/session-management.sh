#!/bin/sh
# xdg-session-management-v1: persisting and restoring window placement across app restarts and ri3-session restarts,
# session replacement across clients, rename/remove, and protocol error checks.
M=/src/target/debug/ri3-msg
C=/src/target/debug/examples/session_client
work=$(mktemp -d /dev/shm/ri3-session-mgmt.XXXXXX)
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

win_state() {
    $M -t get_tree | python3 -c "
import json, sys
def walk(n, ws=None):
    if n.get('type') == 'workspace': ws = n.get('name')
    if n.get('name') == '$1':
        r = n['rect']
        print(f\"{ws} {n.get('floating')} {r['x']},{r['y']} {r['width']}x{r['height']}\")
        return True
    for c in n.get('nodes', []) + n.get('floating_nodes', []):
        if walk(c, ws): return True
    return False
if not walk(json.load(sys.stdin)): print('none')
"
}

win_open() {
    [ "$(win_state "$1")" != none ] && echo yes || echo no
}

# WIDTHxHEIGHT of the window itself, as ri3 asks the app to draw it.
win_size() {
    $M -t get_tree | python3 -c "
import json, sys
def walk(n):
    if n.get('name') == '$1':
        return n['window_rect']
    return next((r for c in n.get('nodes', []) + n.get('floating_nodes', []) if (r := walk(c))), None)
r = walk(json.load(sys.stdin))
print(f\"{r['width']}x{r['height']}\" if r else 'none')
"
}

# 1. Protocol error enforcement.
check "in_use error" "error in_use ok" sh -c "$C error in_use 2>/dev/null | tail -1"
check "already_mapped error" "error already_mapped ok" sh -c "$C error already_mapped 2>/dev/null | tail -1"
check "already_added error" "error already_added ok" sh -c "$C error already_added 2>/dev/null | tail -1"
check "name_in_use error" "error name_in_use ok" sh -c "$C error name_in_use 2>/dev/null | tail -1"

# 2. Create a session, place window floating on workspace 3, then close.
mkfifo "$work/in1"
$C open launch new add main sess-win <"$work/in1" >"$work/out1" &
exec 3>"$work/in1"
check "session created" "yes" sh -c "grep -q '^created ' '$work/out1' && echo yes || echo no"
sid=$(awk '/^created /{print $2; exit}' "$work/out1")
check "window opens" "yes" win_open sess-win
$M '[title="^sess-win$"] move container to workspace 3; workspace 3; [title="^sess-win$"] floating enable, resize set 500 350, move position 200 120' >/dev/null
sleep 0.3
saved_state=$(win_state sess-win)
echo "ok   recorded state: $saved_state"
# Restart ri3 under ri3-session: the window stays in place and the saved session survives the restart.
$M restart >/dev/null
sleep 0.5
check "window survives ri3 restart in place" "$saved_state" win_state sess-win
echo quit >&3
exec 3>&-
check "window closed" "none" win_state sess-win
$M 'workspace 1' >/dev/null

# 3. Restore with session_restore -> restores workspace 3 + floating rect, emitting restored before initial configure.
mkfifo "$work/in2"
$C open session_restore "$sid" restore main sess-win2 <"$work/in2" >"$work/out2" &
exec 4>"$work/in2"
check "session restored event" "restored" sh -c "grep -m1 '^restored$' '$work/out2'"
check "toplevel restored before configure" "toplevel_restored before_configure" sh -c "grep -m1 '^toplevel_restored ' '$work/out2'"
check "restored workspace and geometry" "$saved_state" win_state sess-win2

# Hide via null buffer commit, re-map, and verify session tracking + rename still work.
echo "hide" >&4
check "window 2 hidden" "none" win_state sess-win2
# It answers its sizes a second late now, like an app on a busy machine, so the command below comes before its next
# picture. Once in a full run that picture undid the command (before the fix in ri3-tree the window chose its own size,
# 300x200, and was centered with it; it came back so in step 4). ri3 manages the window again at once, before that
# picture: waiting for it would let the window draw first, and the test would pass without the fix.
echo "slow 1000" >&4
echo "show" >&4
check "window 2 shown again" "yes" win_open sess-win2
seen=$(wc -l <"$work/out2")
$M '[title="^sess-win2$"] move container to workspace 3; workspace 3; [title="^sess-win2$"] floating enable, resize set 500 350, move position 200 120' >/dev/null
check "the command came before window 2 drew again" "no" \
    sh -c "sed -n '/^shown\$/,\$p' '$work/out2' | grep -q '^drew ' && echo yes || echo no"
# Its answer to the command, however many configures came before it: a picture of the size the command gave it.
size=$(win_size sess-win2)
check "window 2 drew the size the command gave it ($size)" "yes" \
    sh -c "tail -n +$((seen + 1)) '$work/out2' | grep -qx 'drew $size' && echo yes || echo no"
check "window 2 keeps the place the command gave it" "$saved_state" win_state sess-win2
echo "slow 0" >&4

# Rename toplevel while active and verify the new name persists.
echo "rename renamed-main" >&4
check "rename acknowledged" "renamed renamed-main" sh -c "grep -m1 '^renamed ' '$work/out2'"
echo quit >&4
exec 4>&-
check "window 2 closed" "none" win_state sess-win2

# 4. Restore with launch on active workspace 1 -> stays on workspace 1 while restoring floating geometry.
$M 'workspace 1' >/dev/null
mkfifo "$work/in3"
$C open launch "$sid" restore renamed-main sess-win3 <"$work/in3" >"$work/out3" &
exec 5>"$work/in3"
check "renamed toplevel restored" "toplevel_restored before_configure" sh -c "grep -m1 '^toplevel_restored ' '$work/out3'"
want_ws1=$(echo "$saved_state" | sed 's/^3 /1 /')
check "launch keeps active workspace with restored floating rect" "$want_ws1" win_state sess-win3

# 5. Another client takes over the same session -> first client receives replaced.
mkfifo "$work/in4"
$C open recover "$sid" restore fresh sess-win4 <"$work/in4" >"$work/out4" &
exec 6>"$work/in4"
check "previous holder receives replaced" "replaced" sh -c "grep -m1 '^replaced$' '$work/out3'"
check "new holder receives restored" "restored" sh -c "grep -m1 '^restored$' '$work/out4'"
check "unknown toplevel name does not emit toplevel_restored" "no" sh -c "sleep 0.2; grep -q '^toplevel_restored ' '$work/out4' && echo yes || echo no"

echo quit >&5; exec 5>&-

# 6. remove_session deletes the session so a subsequent get_session creates a new id.
echo "remove_session" >&6
check "remove_session acknowledged" "removed_session" sh -c "grep -m1 '^removed_session$' '$work/out4'"
echo quit >&6; exec 6>&-
check "window 4 closed" "none" win_state sess-win4

mkfifo "$work/in5"
$C open launch "$sid" restore main sess-win5 <"$work/in5" >"$work/out5" &
exec 7>"$work/in5"
check "removed session creates a new session_id" "yes" sh -c "grep -q '^created ' '$work/out5' && echo yes || echo no"
echo quit >&7; exec 7>&-

echo "== $fails failures"
rm -rf "$work"
$M exit >/dev/null
