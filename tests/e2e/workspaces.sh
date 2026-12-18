#!/bin/sh
# Workspaces for other bars and pagers (ext-workspace), as i3 has them: a group per output, names, which one each
# output shows, urgency; showing one, moving one to another output and making one, also by clicking waybar's buttons.
# Clients: crates/ri3-bar/examples/protocols_client.rs and waybar. Two outputs.
M=/src/target/debug/ri3-msg
P=/src/target/debug/examples/protocols_client
DIR=$(mktemp -d /tmp/ri3-workspaces.XXXXXX)
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
told() { tail -1 "$DIR/told"; }
eventually() { # description want: what the client heard last, before long
    for _ in $(seq 40); do [ "$(told)" = "$2" ] && break; sleep 0.1; done
    check "$1" "$(told)" "$2"
}
window() { # title
    foot -T "$1" sh -c 'sleep 120' &
    for _ in $(seq 50); do $M -t get_tree | grep -q "\"name\":\"$1\"" && return; sleep 0.1; done
}
focused() { $M -t get_workspaces | python3 -c 'import json,sys; print([w["name"] for w in json.load(sys.stdin) if w["focused"]][0])'; }

mkfifo "$DIR/in"
$P workspaces <"$DIR/in" >"$DIR/told" 2>&1 &
exec 3>"$DIR/in"
eventually "a group for each output" "HEADLESS-1: 1* | HEADLESS-2: 2*"
window one
$M 'workspace 3' >/dev/null
window three
eventually "in i3's order, the shown one active" "HEADLESS-1: 1 3* | HEADLESS-2: 2*"
$M 'workspace 1' >/dev/null
$P bell ringing 1 >/dev/null &
for _ in $(seq 50); do $M -t get_tree | grep -q '"name":"ringing"' && break; sleep 0.1; done
$M 'workspace 3' >/dev/null
eventually "urgent while a window on it is" "HEADLESS-1: 1! 3* | HEADLESS-2: 2*"
echo "activate 1" >&3
eventually "activating shows it" "HEADLESS-1: 1* 3 | HEADLESS-2: 2*"
echo "assign 3 HEADLESS-2" >&3
eventually "assigning moves it to the other output, hidden as it was" "HEADLESS-1: 1* | HEADLESS-2: 2* 3"
echo "create HEADLESS-2 fresh" >&3
eventually "creating one on an output shows it there" "HEADLESS-1: 1* | HEADLESS-2: 3 fresh*"
$M 'rename workspace fresh to renamed' >/dev/null
eventually "renamed" "HEADLESS-1: 1* | HEADLESS-2: 3 renamed*"
check "and the user's focus follows i3's rules" "$(focused)" renamed
# Under ri3-session the client goes on with the next ri3 (elsewhere `restart` only reloads the config).
$M restart >/dev/null
sleep 2
eventually "the same after a restart" "HEADLESS-1: 1* | HEADLESS-2: 3 renamed*"
echo "activate 3" >&3
eventually "and it can still ask (the empty one closes)" "HEADLESS-1: 1* | HEADLESS-2: 3*"

# waybar's buttons for the workspaces of its output, and a click on the first one.
if command -v waybar >/dev/null; then
    $M 'focus output HEADLESS-1; workspace 4' >/dev/null
    window four
    cat >"$DIR/waybar.json" <<'J'
{"output": "HEADLESS-1", "layer": "top", "position": "top", "height": 24, "modules-left": ["ext/workspaces"],
 "ext/workspaces": {"format": "{name}", "on-click": "activate"}}
J
    waybar -c "$DIR/waybar.json" >"$DIR/waybar.log" 2>&1 &
    waybar=$!
    # Its bar takes the top of the output once it is there.
    for _ in $(seq 100); do $M -t get_workspaces | grep -q '"y":24' && break; sleep 0.1; done
    check "waybar takes its place" "$($M -t get_workspaces | grep -c '"y":24')" 1
    $P vpointer abs-on HEADLESS-1 5 15 click >/dev/null
    for _ in $(seq 30); do [ "$(focused)" = 1 ] && break; sleep 0.1; done
    check "a click on waybar's first button shows that workspace" "$(focused)" 1
    kill $waybar
fi

exec 3>&-
rm -rf "$DIR"
[ $fails = 0 ] && echo "all checks passed"
$M exit >/dev/null
